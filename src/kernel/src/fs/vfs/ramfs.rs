//! Bounded RAM filesystem. Paths are normalized and mount-relative.
//! An unlinked node retains its slot and byte quota until the last close.
use super::*;
use crate::error::Kind;
use snake_user_abi::layout::{RAMFS_MAX_FILES, RAMFS_MAX_FILE_BYTES, RAMFS_TOTAL_BYTES};

struct Node {
    inode: u64,
    path: Option<String>,
    kind: FileKind,
    data: Vec<u8>,
}

struct Handle {
    id: u64,
    node: usize,
    flags: OpenFlags,
}

#[derive(Default)]
pub(in crate::fs) struct RamFs {
    nodes: Vec<Option<Node>>,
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
        self.nodes
            .iter()
            .position(|n| n.as_ref().and_then(|n| n.path.as_deref()) == Some(path))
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
        let i = self
            .nodes
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.nodes.len());
        if i >= RAMFS_MAX_FILES {
            return Err(Error::new(Kind::NoSpace, "ramfs entry quota"));
        }
        let path = Some(owned(path)?);
        if i == self.nodes.len() {
            self.nodes.try_reserve(1).map_err(oom)?;
            self.nodes.push(None);
        }
        self.next_inode = self
            .next_inode
            .max(1)
            .checked_add(1)
            .ok_or(Error::exhausted("ramfs inode"))?;
        self.nodes[i] = Some(Node {
            inode: self.next_inode,
            path,
            kind,
            data: Vec::new(),
        });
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
            size: node.data.len() as u64,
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
        let n = self.nodes[node].as_mut().unwrap();
        if n.kind == FileKind::Directory {
            return Err(Error::new(Kind::IsDirectory, "ramfs directory"));
        }
        if flags.truncate {
            n.data = Vec::new();
        }
        self.next = id;
        self.handles.push(Handle { id, node, flags });
        Ok(FileHandle { mount: 0, id })
    }

    fn size(&mut self, h: FileHandle) -> Result<u64> {
        Ok(self.nodes[self.handle(h)?.node]
            .as_ref()
            .unwrap()
            .data
            .len() as u64)
    }

    fn read(&mut self, h: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let file = self.handle(h)?;
        if !file.flags.read {
            return Err(Error::invalid("ramfs read access"));
        }
        let data = &self.nodes[file.node].as_ref().unwrap().data;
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
        let start = offset as usize;
        let end = start
            .checked_add(buf.len())
            .filter(|&n| n <= RAMFS_MAX_FILE_BYTES)
            .ok_or(Error::new(Kind::FileTooLarge, "ramfs file quota"))?;
        let used: usize = self.nodes.iter().flatten().map(|n| n.data.len()).sum();
        let data = &mut self.nodes[i].as_mut().unwrap().data;
        if end > data.len() {
            let growth = end - data.len();
            if growth > RAMFS_TOTAL_BYTES - used {
                return Err(Error::new(Kind::NoSpace, "ramfs byte quota"));
            }
            data.try_reserve(growth).map_err(oom)?;
            data.resize(end, 0);
        }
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
        if self.nodes[i].as_ref().unwrap().path.is_none()
            && !self.handles.iter().any(|f| f.node == i)
        {
            self.nodes[i] = None;
        }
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
        let i = self.find(path).unwrap();
        if self.handles.iter().any(|f| f.node == i) {
            self.nodes[i].as_mut().unwrap().path = None;
        } else {
            self.nodes[i] = None;
        }
        Ok(())
    }

    fn readdir(&mut self, path: &str, out: &mut Vec<DirEntry>) -> Result<usize> {
        if self.stat(path)?.kind != FileKind::Directory {
            return Err(Error::new(Kind::NotDirectory, "ramfs readdir"));
        }
        let before = out.len();
        for node in self.nodes.iter().flatten() {
            let Some(full) = &node.path else { continue };
            let (parent, name) = split_parent(full)?;
            if parent == path {
                out.try_reserve(1).map_err(oom)?;
                out.push(DirEntry {
                    name: owned(name)?,
                    kind: node.kind,
                    size: node.data.len() as u64,
                });
            }
        }
        Ok(out.len() - before)
    }
}
