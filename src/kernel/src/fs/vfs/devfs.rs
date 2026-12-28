//! Immutable namespace. Device streams have no filesystem offset or
//! backing file. The descriptor layer binds their identity to live I/O.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Console,
    Framebuffer,
    Input,
    Null,
    Kmsg,
}

const NODES: [(&str, Device); 5] = [
    ("/fb0", Device::Framebuffer),
    ("/console", Device::Console),
    ("/input", Device::Input),
    ("/null", Device::Null),
    ("/kmsg", Device::Kmsg),
];

pub(in crate::fs) struct DevFs;

impl Vfs for DevFs {
    fn fs_type(&self) -> &'static str {
        "devfs"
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
                readonly: true,
            });
        }
        for (name, dev) in NODES {
            if name == path {
                return Ok(FileStat {
                    inode: 2 + dev as u64,
                    kind: FileKind::Device(dev),
                    size: 0,
                    readonly: matches!(dev, Device::Input | Device::Kmsg),
                });
            }
            if snake_logic::path::is_under_mount(path, name) {
                return Err(Error::new(crate::error::Kind::NotDirectory, "devfs node"));
            }
        }
        Err(Error::missing("devfs node"))
    }

    fn readdir(&mut self, path: &str, out: &mut Vec<DirEntry>) -> Result<usize> {
        if self.stat(path)?.kind != FileKind::Directory {
            return Err(Error::new(crate::error::Kind::NotDirectory, "devfs node"));
        }
        for (name, dev) in NODES {
            out.push(DirEntry {
                name: String::from(&name[1..]),
                kind: FileKind::Device(dev),
                size: 0,
            });
        }
        Ok(NODES.len())
    }

    fn open(&mut self, _: &str, _: OpenFlags) -> Result<FileHandle> {
        Err(Error::unsupported("device requires a stream descriptor"))
    }
    fn read(&mut self, _: FileHandle, _: u64, _: &mut [u8]) -> Result<usize> {
        Err(Error::invalid("devfs handle"))
    }
    fn write(&mut self, _: FileHandle, _: u64, _: &[u8]) -> Result<usize> {
        Err(Error::invalid("devfs handle"))
    }
    fn close(&mut self, _: FileHandle) -> Result<()> {
        Err(Error::invalid("devfs handle"))
    }
    fn mkdir(&mut self, _: &str) -> Result<()> {
        Err(Error::new(crate::error::Kind::ReadOnly, "devfs"))
    }
    fn unlink(&mut self, _: &str) -> Result<()> {
        Err(Error::new(crate::error::Kind::ReadOnly, "devfs"))
    }
}
