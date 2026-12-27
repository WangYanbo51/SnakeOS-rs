//! Read-only in-memory root filesystem over a validated cpio `newc` archive.
//!
//! The archive is fully parsed and validated by `snake_logic::initramfs::parse`
//! before `InitRamFs` is constructed, so a malformed archive can never be
//! mounted halfway. Entries borrow the archive bytes in place (zero copy) and
//! each open has its own non-reused handle; file offsets live in `OpenFile`.
//! Every path and handle operation enforces `readonly` metadata and rejects
//! writes, creation, truncation, directory opens and unlink/mkdir.

use super::*;
use crate::error::Kind;
use snake_logic::initramfs::{parse, Entry, EntryKind};

pub(in crate::fs) struct InitRamFs {
    entries: Vec<Entry<'static>>,
    handles: Vec<(u64, usize)>,
    next_id: u64,
}

fn oom(_: alloc::collections::TryReserveError) -> Error {
    Error::exhausted("initramfs allocation")
}

fn owned(s: &str) -> Result<String> {
    let mut name = String::new();
    name.try_reserve_exact(s.len()).map_err(oom)?;
    name.push_str(s);
    Ok(name)
}

fn key_of(path: &str) -> &str {
    path.strip_prefix('/').unwrap_or(path)
}

impl InitRamFs {
    pub(in crate::fs) fn new(archive: &'static [u8]) -> Result<Self> {
        let entries = parse(archive).map_err(|_| Error::corrupt("initramfs archive"))?;
        Ok(Self {
            entries,
            handles: Vec::new(),
            next_id: 0,
        })
    }

    fn find(&self, key: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.path == key)
    }

    fn implicit_dir(&self, key: &str) -> Option<usize> {
        self.entries.iter().position(|e| {
            e.path.len() > key.len()
                && e.path.starts_with(key)
                && e.path.as_bytes()[key.len()] == b'/'
        })
    }

    fn stat_key(&self, key: &str) -> Result<FileStat> {
        if key.is_empty() {
            return Ok(FileStat {
                inode: 1,
                size: 0,
                kind: FileKind::Directory,
                readonly: true,
            });
        }
        if let Some(i) = self.find(key) {
            let entry = &self.entries[i];
            return Ok(FileStat {
                inode: i as u64 + 2,
                size: if entry.kind == EntryKind::Directory {
                    0
                } else {
                    entry.data.len() as u64
                },
                kind: match entry.kind {
                    EntryKind::Directory => FileKind::Directory,
                    EntryKind::File => FileKind::File,
                },
                readonly: true,
            });
        }
        if let Some(first) = self.implicit_dir(key) {
            return Ok(FileStat {
                inode: (1 << 63) | ((first as u64) << 16) | key.len() as u64,
                size: 0,
                kind: FileKind::Directory,
                readonly: true,
            });
        }
        for (pos, _) in key.match_indices('/') {
            if let Some(i) = self.find(&key[..pos]) {
                if self.entries[i].kind == EntryKind::File {
                    return Err(Error::new(Kind::NotDirectory, "initramfs file parent"));
                }
            }
        }
        Err(Error::missing("initramfs entry"))
    }

    fn file_at(&self, handle: FileHandle) -> Result<&'static [u8]> {
        let &(_, idx) = self
            .handles
            .iter()
            .find(|(id, _)| *id == handle.id)
            .ok_or(Error::invalid("closed initramfs handle"))?;
        let entry = self
            .entries
            .get(idx)
            .ok_or(Error::invalid("initramfs handle"))?;
        if entry.kind != EntryKind::File {
            return Err(Error::new(Kind::IsDirectory, "initramfs directory"));
        }
        Ok(entry.data)
    }
}

impl Vfs for InitRamFs {
    fn fs_type(&self) -> &'static str {
        "initramfs"
    }

    fn lookup(&mut self, path: &str) -> Result<FileStat> {
        self.stat(path)
    }

    fn open(&mut self, path: &str, flags: OpenFlags) -> Result<FileHandle> {
        if flags.write || flags.create || flags.truncate {
            return Err(Error::new(Kind::ReadOnly, "initramfs write open"));
        }
        if !flags.read {
            return Err(Error::invalid("initramfs access mode"));
        }
        let key = key_of(path);
        if self.stat_key(key)?.kind == FileKind::Directory {
            return Err(Error::new(Kind::IsDirectory, "initramfs directory"));
        }
        let index = self.find(key).ok_or(Error::missing("initramfs file"))?;
        let id = self
            .next_id
            .checked_add(1)
            .ok_or(Error::exhausted("initramfs handle id"))?;
        self.handles.try_reserve(1).map_err(oom)?;
        self.handles.push((id, index));
        self.next_id = id;
        Ok(FileHandle { mount: 0, id })
    }

    fn read(&mut self, handle: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let data = self.file_at(handle)?;
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let tail = data.get(start..).unwrap_or(&[]);
        let n = tail.len().min(buf.len());
        buf[..n].copy_from_slice(&tail[..n]);
        Ok(n)
    }

    fn write(&mut self, _handle: FileHandle, _offset: u64, _buf: &[u8]) -> Result<usize> {
        Err(Error::new(Kind::ReadOnly, "initramfs read-only"))
    }

    fn size(&mut self, handle: FileHandle) -> Result<u64> {
        Ok(self.file_at(handle)?.len() as u64)
    }

    fn close(&mut self, handle: FileHandle) -> Result<()> {
        let i = self
            .handles
            .iter()
            .position(|(id, _)| *id == handle.id)
            .ok_or(Error::invalid("closed initramfs handle"))?;
        self.handles.swap_remove(i);
        Ok(())
    }

    fn readdir(&mut self, path: &str, out: &mut Vec<DirEntry>) -> Result<usize> {
        if self.stat(path)?.kind != FileKind::Directory {
            return Err(Error::new(Kind::NotDirectory, "initramfs readdir"));
        }
        let key = key_of(path);
        let before = out.len();
        for entry in &self.entries {
            // Direct children only: strip `key/` and reject nested names.
            let rest = if key.is_empty() {
                entry.path
            } else {
                match entry
                    .path
                    .strip_prefix(key)
                    .and_then(|r| r.strip_prefix('/'))
                {
                    Some(r) => r,
                    None => continue,
                }
            };
            if rest.is_empty() {
                continue;
            }
            let name = match rest.find('/') {
                Some(pos) => &rest[..pos],
                None => rest,
            };
            if out.iter().any(|e: &DirEntry| e.name == name) {
                continue;
            }
            // Direct entry when `rest == name`; deeper prefix otherwise.
            let (kind, size) = if rest.len() == name.len() {
                let kind = match entry.kind {
                    EntryKind::Directory => FileKind::Directory,
                    EntryKind::File => FileKind::File,
                };
                (kind, entry.data.len() as u64)
            } else {
                (FileKind::Directory, 0)
            };
            out.try_reserve(1).map_err(oom)?;
            out.push(DirEntry {
                name: owned(name)?,
                kind,
                size,
            });
        }
        Ok(out.len() - before)
    }

    fn stat(&mut self, path: &str) -> Result<FileStat> {
        self.stat_key(key_of(path))
    }

    fn mkdir(&mut self, _path: &str) -> Result<()> {
        Err(Error::new(Kind::ReadOnly, "initramfs mkdir"))
    }

    fn unlink(&mut self, _path: &str) -> Result<()> {
        Err(Error::new(Kind::ReadOnly, "initramfs unlink"))
    }
}
