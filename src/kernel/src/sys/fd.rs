//! Each running process owns one table independently of its ELF image.
//! Cloning copies slots and shares open descriptions. Never hold the file
//! lock while copying user memory or calling the console sink.
use super::Output;
use crate::arch::sync::IrqLock;
use snake_user_abi::{
    errno::{EBADF, EINVAL, EMFILE, ESPIPE},
    layout::{MAX_FDS, MAX_PROCS},
    types::*,
    Errno,
};

enum Target {
    Console(Output),
    #[cfg(feature = "selftest")]
    Seekable(u64),
}

// PID 1 occupies a process slot. The supervisor owns no descriptors.
// Each live file has at least one slot. No heap allocation during startup,
// duplication or teardown. Only short metadata operations run with IF=0.
type Slot = IrqLock<Option<OpenFile>>;
const CAPACITY: usize = MAX_PROCS * MAX_FDS;
static FILES: [Slot; CAPACITY] = [const { IrqLock::new(None) }; CAPACITY];

struct OpenFile {
    refs: usize,
    target: Target,
    status: u32,
    offset: u64,
}

struct Descriptor {
    file: &'static Slot,
    flags: u32,
}

impl Clone for Descriptor {
    fn clone(&self) -> Self {
        self.file.lock().as_mut().unwrap().refs += 1;
        Self {
            file: self.file,
            flags: self.flags,
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        let mut slot = self.file.lock();
        let file = slot.as_mut().unwrap();
        file.refs -= 1;
        if file.refs == 0 {
            *slot = None;
        }
    }
}

#[derive(Clone)]
pub(super) struct FdTable {
    slots: [Option<Descriptor>; MAX_FDS],
}

impl FdTable {
    pub(super) fn standard(output: Output) -> Self {
        let mut table = Self {
            slots: [const { None }; MAX_FDS],
        };
        for mode in [O_RDONLY, O_WRONLY, O_WRONLY] {
            table
                .install(Target::Console(output), mode)
                .expect("three standard slots");
        }
        table
    }

    // The caller validates open flags against the backend before installation.
    fn install(&mut self, target: Target, flags: u32) -> Result<i32, Errno> {
        let fd = self.slots.iter().position(Option::is_none).ok_or(EMFILE)?;
        for file in &FILES {
            let mut slot = file.lock();
            if slot.is_none() {
                *slot = Some(OpenFile {
                    refs: 1,
                    target,
                    status: flags & (O_ACCMODE | O_APPEND | O_NONBLOCK),
                    offset: 0,
                });
                self.slots[fd] = Some(Descriptor {
                    file,
                    flags: flags & O_CLOEXEC,
                });
                return Ok(fd as i32);
            }
        }
        Err(EMFILE)
    }

    fn get(&self, fd: i32) -> Result<&Descriptor, Errno> {
        self.slots
            .get(fd as usize)
            .and_then(Option::as_ref)
            .ok_or(EBADF)
    }

    pub(super) fn close(&mut self, fd: i32) -> Result<i64, Errno> {
        self.slots
            .get_mut(fd as usize)
            .and_then(Option::take)
            .ok_or(EBADF)?;
        Ok(0)
    }

    pub(super) fn dup2(&mut self, old: i32, new: i32) -> Result<i64, Errno> {
        let source = self.get(old)?;
        if old != new {
            let mut copy = source.clone();
            copy.flags = 0;
            *self.slots.get_mut(new as usize).ok_or(EBADF)? = Some(copy);
        }
        Ok(new as i64)
    }

    pub(super) fn fcntl(&mut self, fd: i32, cmd: u32, arg: u32) -> Result<i64, Errno> {
        let desc = self
            .slots
            .get_mut(fd as usize)
            .and_then(Option::as_mut)
            .ok_or(EBADF)?;
        match cmd {
            F_GETFD => return Ok(desc.flags as i64),
            F_SETFD => desc.flags = arg & O_CLOEXEC,
            F_GETFL => return Ok(desc.file.lock().as_ref().unwrap().status as i64),
            F_SETFL => {
                let mut slot = desc.file.lock();
                let file = slot.as_mut().unwrap();
                file.status = (file.status & !O_NONBLOCK) | (arg & O_NONBLOCK);
            }
            _ => return Err(EINVAL),
        }
        Ok(0)
    }

    pub(super) fn seek(&self, fd: i32, delta: i64, whence: u32) -> Result<i64, Errno> {
        let mut slot = self.get(fd)?.file.lock();
        let file = slot.as_mut().unwrap();
        if !matches!(whence, SEEK_SET | SEEK_CUR | SEEK_END) {
            return Err(EINVAL);
        }
        let size = file.target.size().ok_or(ESPIPE)?;
        let next = seek_position(file.offset, size, delta, whence)?;
        file.offset = next as u64;
        Ok(next)
    }

    pub(super) fn writer(&self, fd: i32) -> Result<Output, Errno> {
        let slot = self.get(fd)?.file.lock();
        let file = slot.as_ref().unwrap();
        if file.status & O_ACCMODE == O_RDONLY {
            return Err(EBADF);
        }
        match file.target {
            Target::Console(output) => Ok(output),
            #[cfg(feature = "selftest")]
            Target::Seekable(_) => Err(EBADF),
        }
    }

    // Called only after a replacement image has been prepared successfully.
    #[cfg_attr(not(feature = "selftest"), allow(dead_code))]
    pub(super) fn close_on_exec(&mut self) {
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(|d| d.flags & O_CLOEXEC != 0) {
                *slot = None;
            }
        }
    }
}

impl Target {
    fn size(&self) -> Option<u64> {
        match self {
            Self::Console(_) => None,
            #[cfg(feature = "selftest")]
            Self::Seekable(size) => Some(*size),
        }
    }
}

#[cfg(feature = "selftest")]
pub(super) fn selftest() {
    use snake_user_abi::errno::EOVERFLOW;
    let mut parent = FdTable::standard(|_| {});
    let flags = O_RDWR | O_CREATE | O_TRUNC | O_CLOEXEC | O_APPEND;
    let fd = parent.install(Target::Seekable(30), flags).unwrap();
    assert_eq!(fd, 3);
    let shared = parent.get(fd).unwrap().file;
    let mut child = parent.clone();
    assert_eq!(child.dup2(fd, 1), Ok(1));
    assert_eq!(child.fcntl(1, F_GETFD, 0), Ok(0));
    assert_eq!(child.fcntl(fd, F_GETFD, 0), Ok(O_CLOEXEC as i64));
    assert_eq!(child.fcntl(1, F_SETFL, u32::MAX), Ok(0));
    assert_eq!(
        parent.fcntl(fd, F_GETFL, 0),
        Ok((O_RDWR | O_APPEND | O_NONBLOCK) as i64)
    );
    assert_eq!(parent.seek(fd, -5, SEEK_END), Ok(25));
    assert_eq!(child.seek(1, 2, SEEK_CUR), Ok(27));
    assert_eq!(child.seek(fd, i64::MAX, SEEK_CUR), Err(EOVERFLOW));
    assert_eq!(child.seek(fd, -28, SEEK_CUR), Err(EINVAL));
    assert_eq!(parent.seek(fd, 0, SEEK_CUR), Ok(27));
    child.close_on_exec();
    assert_eq!(child.close(fd), Err(EBADF));
    assert_eq!(parent.close(fd), Ok(0));
    assert_eq!(child.seek(1, 0, SEEK_CUR), Ok(27));
    assert_eq!(child.install(Target::Seekable(30), O_RDONLY), Ok(fd));
    assert_eq!(child.seek(fd, 0, SEEK_CUR), Ok(0));
    for i in 4..MAX_FDS {
        child.dup2(1, i as i32).unwrap();
    }
    assert_eq!(child.install(Target::Seekable(0), 0), Err(EMFILE));
    assert!(shared.lock().is_some());
    drop(child);
    assert!(shared.lock().is_none());
}

#[cfg(feature = "selftest")]
pub(super) fn assert_idle() {
    assert!(FILES.iter().all(|file| file.lock().is_none()));
}
