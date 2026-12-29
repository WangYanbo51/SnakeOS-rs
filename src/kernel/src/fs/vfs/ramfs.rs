//! Shared namespace for bounded ramfs and an optional indexed source disk.
//! An unlinked node retains its slot and byte quota until the last close.
mod source;
use super::*;
use crate::error::Kind;
use snake_user_abi::layout::{RAMFS_MAX_FILES, RAMFS_MAX_FILE_BYTES, RAMFS_TOTAL_BYTES};
use source::{Edit, Extent, Source};

struct Node {
    permissions: Permissions,
    inode: u64,
    base: Option<Extent>,
    kind: FileKind,
    data: Vec<u8>,
}

impl Node {
    fn len(&self) -> usize {
        self.base.map_or(self.data.len(), |x| x.size)
    }
}

struct Handle {
    id: u64,
    node: usize,
    flags: OpenFlags,
    lock: u32,
}

#[derive(Default)]
pub(in crate::fs) struct RamFs {
    source: Option<Source>,
    nodes: Vec<Option<Node>>,
    names: Vec<(String, usize)>,
    handles: Vec<Handle>,
    next: u64,
    next_inode: u64,
}

fn oom(_: alloc::collections::TryReserveError) -> Error {
    Error::exhausted("ramfs allocation")
}

fn owned(s: &str) -> Result<String> {
    let mut name = String::new();
    name.try_reserve_exact(s.len()).map_err(oom)?;
    name.push_str(s);
    Ok(name)
}

impl RamFs {
    fn find(&self, path: &str) -> Option<usize> {
        self.names
            .binary_search_by(|x| x.0.as_str().cmp(path))
            .ok()
            .map(|i| self.names[i].1)
    }

    fn insert_name(&mut self, name: String, i: usize) {
        let pos = self.names.partition_point(|x| x.0 < name);
        self.names.insert(pos, (name, i));
    }

    fn limit(&self) -> usize {
        if self.source.is_some() {
            source::LIMIT
        } else {
            RAMFS_MAX_FILES
        }
    }

    fn reserve_name(&mut self) -> Result<()> {
        if self.names.len() >= self.limit() {
            return Err(Error::new(Kind::NoSpace, "ramfs name quota"));
        }
        self.names.try_reserve(1).map_err(oom)
    }

    fn collect(&mut self, i: usize) {
        if !self.names.iter().any(|x| x.1 == i) && !self.handles.iter().any(|f| f.node == i) {
            self.nodes[i] = None;
        }
    }

    fn parent(&self, path: &str) -> Result<()> {
        for (i, _) in path.match_indices('/').skip(1) {
            let index = self
                .find(&path[..i])
                .ok_or(Error::missing("ramfs parent"))?;
            if self.nodes[index].as_ref().unwrap().kind != FileKind::Directory {
                return Err(Error::new(Kind::NotDirectory, "ramfs parent"));
            }
        }
        Ok(())
    }

    fn create(&mut self, path: &str, kind: FileKind) -> Result<usize> {
        self.parent(path)?;
        if path == "/" || self.find(path).is_some() {
            return Err(Error::conflict("entry exists"));
        }
        let i = self
            .nodes
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.nodes.len());
        if i >= self.limit() {
            return Err(Error::new(Kind::NoSpace, "ramfs entry quota"));
        }
        self.reserve_name()?;
        let path = owned(path)?;
        if i == self.nodes.len() {
            self.nodes.try_reserve(1).map_err(oom)?;
            self.nodes.push(None);
        }
        self.next_inode = self
            .next_inode
            .max(1)
            .checked_add(1)
            .ok_or(Error::exhausted("ramfs inode"))?;
        self.log(if kind == FileKind::Directory {
            Edit::Dir(&path)
        } else {
            Edit::File(&path)
        })?;
        self.nodes[i] = Some(Node {
            permissions: Permissions::root(if kind == FileKind::Directory {
                0o755
            } else {
                0o644
            }),
            base: None,
            inode: self.next_inode,
            kind,
            data: Vec::new(),
        });
        self.insert_name(path, i);
        Ok(i)
    }

    fn handle(&self, h: FileHandle) -> Result<&Handle> {
        self.handles
            .iter()
            .find(|f| f.id == h.id)
            .ok_or(Error::invalid("ramfs handle"))
    }
}

impl Vfs for RamFs {
    fn permissions(&mut self, path: &str) -> Option<&mut Permissions> {
        let i = self.find(path)?;
        Some(&mut self.nodes[i].as_mut()?.permissions)
    }

    fn handle_mode(&self, h: FileHandle) -> Option<u32> {
        let i = self.handle(h).ok()?.node;
        Some(self.nodes[i].as_ref()?.permissions.mode)
    }

    fn fs_type(&self) -> &'static str {
        "ramfs"
    }

    fn lookup(&mut self, path: &str) -> Result<FileStat> {
        self.stat(path)
    }

    fn stat(&mut self, path: &str) -> Result<FileStat> {
        if path == "/" {
            return Ok(FileStat {
                inode: 1,
                kind: FileKind::Directory,
                size: 0,
                readonly: false,
            });
        }
        self.parent(path)?;
        let i = self.find(path).ok_or(Error::missing("ramfs entry"))?;
        let node = self.nodes[i].as_ref().unwrap();
        Ok(FileStat {
            inode: node.inode,
            kind: node.kind,
            size: node.len() as u64,
            readonly: false,
        })
    }

    fn open(&mut self, path: &str, flags: OpenFlags) -> Result<FileHandle> {
        if !flags.write && (!flags.read || flags.truncate) {
            return Err(Error::invalid("ramfs access mode"));
        }
        if path == "/" {
            return Err(Error::new(Kind::IsDirectory, "ramfs root"));
        }
        self.handles.try_reserve(1).map_err(oom)?;
        let id = self
            .next
            .checked_add(1)
            .ok_or(Error::exhausted("ramfs handle id"))?;
        let node = match self.find(path) {
            Some(i) => i,
            None if flags.create => self.create(path, FileKind::File)?,
            None => {
                self.parent(path)?;
                return Err(Error::missing("ramfs file"));
            }
        };
        let n = self.nodes[node].as_ref().unwrap();
        if n.kind == FileKind::Directory {
            return Err(Error::new(Kind::IsDirectory, "ramfs directory"));
        }
        if flags.truncate && n.len() != 0 {
            self.log(Edit::Truncate(path))?;
            let n = self.nodes[node].as_mut().unwrap();
            n.base = None;
            n.data = Vec::new();
        }
        self.next = id;
        self.handles.push(Handle {
            id,
            node,
            flags,
            lock: 0,
        });
        Ok(FileHandle { mount: 0, id })
    }

    fn size(&mut self, h: FileHandle) -> Result<u64> {
        Ok(self.nodes[self.handle(h)?.node].as_ref().unwrap().len() as u64)
    }

    fn read(&mut self, h: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let file = self.handle(h)?;
        if !file.flags.read {
            return Err(Error::invalid("ramfs read access"));
        }
        let node = self.nodes[file.node].as_ref().unwrap();
        if let Some(base) = node.base {
            return base.read(offset as usize, buf);
        }
        let data = &node.data;
        let tail = data.get(offset as usize..).unwrap_or_default();
        let n = tail.len().min(buf.len());
        buf[..n].copy_from_slice(&tail[..n]);
        Ok(n)
    }

    fn write(&mut self, h: FileHandle, offset: u64, buf: &[u8]) -> Result<usize> {
        let file = self.handle(h)?;
        if !file.flags.write {
            return Err(Error::invalid("ramfs write access"));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let i = file.node;
        let (max_file, total) = if self.source.is_some() {
            (16 << 20, 64 << 20)
        } else {
            (RAMFS_MAX_FILE_BYTES, RAMFS_TOTAL_BYTES)
        };
        let buf = if self.source.is_some() {
            &buf[..buf.len().min(source::CHUNK)]
        } else {
            buf
        };
        let start = offset as usize;
        let end = start
            .checked_add(buf.len())
            .ok_or(Error::new(Kind::FileTooLarge, "write overflow"))?;
        let n = self.nodes[i].as_ref().unwrap();
        let size = end.max(n.len());
        if size > max_file {
            return Err(Error::new(Kind::FileTooLarge, "file quota"));
        }
        let growth = size - n.data.len();
        if growth != 0 {
            let used: usize = self.nodes.iter().flatten().map(|n| n.data.len()).sum();
            if growth > total - used {
                return Err(Error::new(Kind::NoSpace, "byte quota"));
            }
        }
        let node = self.nodes[i].as_mut().unwrap();
        node.data.try_reserve(growth).map_err(oom)?;
        if let Some(base) = node.base {
            node.data.resize(base.size, 0);
            if let Err(e) = base.read(0, &mut node.data) {
                node.data = Vec::new();
                return Err(e);
            }
            node.base = None;
        }
        // Orphaned handles stay usable but have no persistent directory entry.
        if let Some(source) = &mut self.source {
            if let Some((name, _)) = self.names.iter().find(|x| x.1 == i) {
                source.append(Edit::Write(name, offset, buf))?;
            }
        }
        let data = &mut node.data;
        data.resize(size, 0);
        data[start..end].copy_from_slice(buf);
        Ok(buf.len())
    }

    fn close(&mut self, h: FileHandle) -> Result<()> {
        let pos = self
            .handles
            .iter()
            .position(|f| f.id == h.id)
            .ok_or(Error::invalid("ramfs handle"))?;
        let i = self.handles.swap_remove(pos).node;
        self.collect(i);
        Ok(())
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        if path == "/" || self.find(path).is_some() {
            return Err(Error::conflict("ramfs entry exists"));
        }
        self.create(path, FileKind::Directory).map(|_| ())
    }

    fn unlink(&mut self, path: &str) -> Result<()> {
        if self.stat(path)?.kind == FileKind::Directory {
            return Err(Error::new(Kind::IsDirectory, "ramfs directory"));
        }
        let pos = self.names.iter().position(|x| x.0 == path).unwrap();
        self.log(Edit::Unlink(path))?;
        let i = self.names.remove(pos).1;
        self.collect(i);
        Ok(())
    }

    fn link(&mut self, old: &str, new: &str) -> Result<()> {
        if self.stat(old)?.kind != FileKind::File {
            return Err(Error::new(Kind::IsDirectory, "link directory"));
        }
        self.parent(new)?;
        if new == "/" || self.find(new).is_some() {
            return Err(Error::conflict("link exists"));
        }
        self.reserve_name()?;
        let name = owned(new)?;
        self.log(Edit::Link(old, new))?;
        self.insert_name(name, self.find(old).unwrap());
        Ok(())
    }

    fn rename(&mut self, old: &str, new: &str) -> Result<()> {
        if self.stat(old)?.kind != FileKind::File {
            return Err(Error::new(Kind::IsDirectory, "rename directory"));
        }
        self.parent(new)?;
        if new == "/" {
            return Err(Error::new(Kind::IsDirectory, "rename root"));
        }
        let src = self.find(old).unwrap();
        if let Some(dest) = self.find(new) {
            if src == dest {
                return Ok(());
            }
            if self.nodes[dest].as_ref().unwrap().kind != FileKind::File {
                return Err(Error::new(Kind::IsDirectory, "rename target"));
            }
            self.log(Edit::Rename(old, new))?;
            // No allocations or fallible work after the first mutation.
            self.names.iter_mut().find(|x| x.0 == new).unwrap().1 = src;
            self.names.retain(|x| x.0 != old);
            self.collect(dest);
        } else {
            let name = owned(new)?;
            self.log(Edit::Rename(old, new))?;
            self.names.retain(|x| x.0 != old);
            self.insert_name(name, src);
        }
        Ok(())
    }

    fn try_lock(&mut self, h: FileHandle, mode: u32) -> Result<bool> {
        let node = self.handle(h)?.node;
        if mode != 0
            && self.handles.iter().any(|f| {
                f.node == node
                    && f.id != h.id
                    && f.lock != 0
                    && (mode == snake_user_abi::types::LOCK_EX
                        || f.lock == snake_user_abi::types::LOCK_EX)
            })
        {
            return Ok(false);
        }
        self.handles.iter_mut().find(|f| f.id == h.id).unwrap().lock = mode;
        Ok(true)
    }

    fn readdir(&mut self, path: &str, out: &mut Vec<DirEntry>) -> Result<usize> {
        if self.stat(path)?.kind != FileKind::Directory {
            return Err(Error::new(Kind::NotDirectory, "ramfs readdir"));
        }
        let before = out.len();
        for (full, i) in &self.names {
            let node = self.nodes[*i].as_ref().unwrap();
            let (parent, name) = split_parent(full)?;
            if parent == path {
                out.try_reserve(1).map_err(oom)?;
                out.push(DirEntry {
                    name: owned(name)?,
                    kind: node.kind,
                    size: node.len() as u64,
                });
            }
        }
        Ok(out.len() - before)
    }
}
