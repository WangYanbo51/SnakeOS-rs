//! Read-only virtual files. Each open owns its bytes until the last close.
//! Formatting runs after subsystem guards are released.
use super::*;
use crate::{
    block,
    error::Kind,
    task::{
        process::{self, ProcessInfo},
        time,
    },
};
use core::fmt::{self, Write};

pub(crate) struct Memory {
    pub total_kib: usize,
    pub free_kib: usize,
    pub heap_kib: usize,
    pub heap_used_kib: usize,
}

pub(crate) struct System {
    pub memory: fn() -> Option<Memory>,
    pub cpu: String,
    pub pci: String,
}

fn oom() -> Error {
    Error::exhausted("system information")
}
fn ro() -> Error {
    Error::new(Kind::ReadOnly, "system information")
}
fn missing() -> Error {
    Error::missing("information node")
}

#[derive(Default)]
pub(crate) struct Text(String);
impl Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.try_reserve(s.len()).map_err(|_| fmt::Error)?;
        self.0.push_str(s);
        Ok(())
    }
}
impl Text {
    pub(crate) fn append(&mut self, args: fmt::Arguments<'_>) -> Result<()> {
        self.write_fmt(args).map_err(|_| oom())
    }
    pub(crate) fn finish(self) -> String {
        self.0
    }
}

enum Data {
    Proc {
        memory: fn() -> Option<Memory>,
        mounts: String,
    },
    Sys {
        cpu: String,
        pci: String,
    },
}
struct InfoFs {
    data: Data,
    opened: Vec<(u64, String)>,
    next: u64,
}

impl MountTable {
    /// Production mounts are fixed after boot. Capture their effective policy
    /// here rather than recursively acquiring the mount mutex on each open.
    pub(in crate::fs) fn mount_info(
        &mut self,
        system: System,
        policy: impl Fn(u32, &'static str) -> (&'static str, &'static str),
    ) -> Result<()> {
        let mut text = Text::default();
        text.append(format_args!("PATH TYPE MODE\n"))?;
        for m in &self.mounts {
            let (kind, mode) = policy(m.id, m.fs.fs_type());
            text.append(format_args!("{} {kind} {mode}\n", m.point))?;
        }
        text.append(format_args!("/proc procfs ro\n/sys sysfs ro\n"))?;
        self.mount(
            "/proc",
            Box::new(InfoFs::new(Data::Proc {
                memory: system.memory,
                mounts: text.finish(),
            })),
        )?;
        self.mount(
            "/sys",
            Box::new(InfoFs::new(Data::Sys {
                cpu: system.cpu,
                pci: system.pci,
            })),
        )?;
        Ok(())
    }
}

const PROC: &[&str] = &["processes", "meminfo", "uptime", "mounts"];
const SYS: &[&str] = &["cpu", "pci", "block"];

enum Node<'a> {
    Root,
    File(&'a str, usize),
    Pid(ProcessInfo),
    Status(ProcessInfo),
}
impl Node<'_> {
    fn meta(&self) -> FileStat {
        let (inode, kind) = match self {
            Self::Root => (1, FileKind::Directory),
            Self::File(_, i) => (2 + *i as u64, FileKind::File),
            Self::Pid(p) => (16 + 2 * p.pid as u64, FileKind::Directory),
            Self::Status(p) => (17 + 2 * p.pid as u64, FileKind::File),
        };
        FileStat {
            inode,
            kind,
            size: 0,
            readonly: true,
        }
    }
}
impl InfoFs {
    fn new(data: Data) -> Self {
        Self {
            data,
            opened: Vec::new(),
            next: 0,
        }
    }
    fn files(&self) -> &'static [&'static str] {
        match self.data {
            Data::Proc { .. } => PROC,
            Data::Sys { .. } => SYS,
        }
    }
    fn resolve<'a>(&self, path: &'a str) -> Result<Node<'a>> {
        if path == "/" {
            return Ok(Node::Root);
        }
        let mut parts = path.trim_start_matches('/').split('/');
        let first = parts.next().ok_or_else(missing)?;
        if let Some(i) = self.files().iter().position(|&s| s == first) {
            if parts.next().is_some() {
                return Err(Error::new(Kind::NotDirectory, "info file"));
            }
            return Ok(Node::File(first, i));
        }
        if !matches!(self.data, Data::Proc { .. })
            || !first
                .as_bytes()
                .first()
                .is_some_and(|b| matches!(b, b'1'..=b'9'))
        {
            return Err(missing());
        }
        let pid = first.parse::<i64>().map_err(|_| missing())?;
        if pid as u64 > (u64::MAX - 17) / 2 {
            return Err(missing());
        }
        let p = process::snapshot()?
            .into_iter()
            .find(|p| p.pid == pid)
            .ok_or_else(missing)?;
        match parts.next() {
            None => Ok(Node::Pid(p)),
            Some("status") if parts.next().is_none() => Ok(Node::Status(p)),
            Some("status") => Err(Error::new(Kind::NotDirectory, "process status")),
            _ => Err(missing()),
        }
    }
    fn render(&self, node: Node<'_>) -> Result<String> {
        let mut t = Text::default();
        match (&self.data, node) {
            (_, Node::Root | Node::Pid(_)) => {
                return Err(Error::new(Kind::IsDirectory, "information directory"))
            }
            (_, Node::Status(p)) => {
                t.append(format_args!(
                    "Pid: {}\nPPid: {}\nState: {}\nName: {}\n",
                    p.pid, p.parent, p.state, p.name
                ))?;
                if let Some(tid) = p.tid {
                    t.append(format_args!("Tid: {tid}\n"))?
                }
            }
            (_, Node::File("processes", _)) => {
                t.append(format_args!("PID PPID STATE NAME\n"))?;
                for p in process::snapshot()? {
                    t.append(format_args!(
                        "{} {} {} {}\n",
                        p.pid, p.parent, p.state, p.name
                    ))?
                }
            }
            (Data::Proc { memory, .. }, Node::File("meminfo", _)) => {
                let m = memory().ok_or_else(oom)?;
                t.append(format_args!(
                    "MemTotal: {} KiB\nMemFree: {} KiB\nHeapTotal: {} KiB\nHeapUsed: {} KiB\n",
                    m.total_kib, m.free_kib, m.heap_kib, m.heap_used_kib
                ))?;
            }
            (_, Node::File("uptime", _)) => {
                let ms = time::uptime_us() / 1000;
                t.append(format_args!("{}.{:03}\n", ms / 1000, ms % 1000))?;
            }
            (Data::Proc { mounts, .. }, Node::File("mounts", _)) => {
                t.append(format_args!("{mounts}"))?
            }
            (Data::Sys { cpu, .. }, Node::File("cpu", _)) => t.append(format_args!("{cpu}"))?,
            (Data::Sys { pci, .. }, Node::File("pci", _)) => t.append(format_args!("{pci}"))?,
            (_, Node::File("block", _)) => {
                t.append(format_args!("ID NAME BLOCKS BLOCK_BYTES\n"))?;
                for id in (0..block::count()).filter_map(block::id_at) {
                    if let Some((name, bytes, count)) = block::info(id) {
                        t.append(format_args!("{id} {name} {count} {bytes}\n"))?;
                    }
                }
            }
            _ => return Err(missing()),
        }
        Ok(t.finish())
    }
    fn bytes(&self, h: FileHandle) -> Result<&[u8]> {
        self.opened
            .iter()
            .find(|x| x.0 == h.id)
            .map(|x| x.1.as_bytes())
            .ok_or(Error::invalid("info handle"))
    }
}

impl Vfs for InfoFs {
    fn fs_type(&self) -> &'static str {
        match self.data {
            Data::Proc { .. } => "procfs",
            Data::Sys { .. } => "sysfs",
        }
    }
    fn stat(&mut self, path: &str) -> Result<FileStat> {
        Ok(self.resolve(path)?.meta())
    }
    fn lookup(&mut self, path: &str) -> Result<FileStat> {
        self.stat(path)
    }
    fn open(&mut self, path: &str, flags: OpenFlags) -> Result<FileHandle> {
        if !flags.read || flags.write || flags.create || flags.truncate {
            return Err(ro());
        }
        let text = self.render(self.resolve(path)?)?;
        self.opened.try_reserve(1).map_err(|_| oom())?;
        self.next = self.next.checked_add(1).ok_or_else(oom)?;
        self.opened.push((self.next, text));
        Ok(FileHandle {
            mount: 0,
            id: self.next,
        })
    }
    fn read(&mut self, h: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let data = self.bytes(h)?.get(offset as usize..).unwrap_or_default();
        let n = buf.len().min(data.len());
        buf[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }
    fn size(&mut self, h: FileHandle) -> Result<u64> {
        Ok(self.bytes(h)?.len() as u64)
    }
    fn close(&mut self, h: FileHandle) -> Result<()> {
        let i = self
            .opened
            .iter()
            .position(|x| x.0 == h.id)
            .ok_or(Error::invalid("info close"))?;
        self.opened.swap_remove(i);
        Ok(())
    }
    fn readdir(&mut self, path: &str, out: &mut Vec<DirEntry>) -> Result<usize> {
        let before = out.len();
        let mut add = |name: fmt::Arguments<'_>, kind| -> Result<()> {
            let mut t = Text::default();
            t.append(name)?;
            out.try_reserve(1).map_err(|_| oom())?;
            out.push(DirEntry {
                name: t.finish(),
                kind,
                size: 0,
            });
            Ok(())
        };
        match self.resolve(path)? {
            Node::Root => {
                for name in self.files() {
                    add(format_args!("{name}"), FileKind::File)?
                }
                if matches!(self.data, Data::Proc { .. }) {
                    for p in process::snapshot()? {
                        add(format_args!("{}", p.pid), FileKind::Directory)?
                    }
                }
            }
            Node::Pid(_) => add(format_args!("status"), FileKind::File)?,
            _ => return Err(Error::new(Kind::NotDirectory, "info file")),
        }
        Ok(out.len() - before)
    }
    fn write(&mut self, _: FileHandle, _: u64, _: &[u8]) -> Result<usize> {
        Err(ro())
    }
    fn mkdir(&mut self, _: &str) -> Result<()> {
        Err(ro())
    }
    fn unlink(&mut self, _: &str) -> Result<()> {
        Err(ro())
    }
}
