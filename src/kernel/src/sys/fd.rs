//! Each running process owns one table independently of its ELF image.
//! Cloning copies slots and shares open descriptions. Never hold the file
//! metadata lock while copying user memory or calling a backend.
use super::{devices, dispatch::fs_errno, framebuffer, Output};
use crate::arch::sync::IrqLock;
use crate::mm::address_space::SharedMemory;
use crate::{
    fs::{
        runtime,
        vfs::{Device, FileHandle, FileKind, OpenFlags},
    },
    task::sync::Mutex,
};
use snake_user_abi::{
    errno::{EBADF, EINVAL, EMFILE, ESPIPE},
    layout::{MAX_FDS, MAX_PROCS},
    types::*,
    Errno,
};

// Only a failure materializing user memory may terminate the process.
// Resource exhaustion in a filesystem is an ordinary syscall error.
pub(super) enum IoError {
    UserCopy(Errno),
    File(Errno),
}

impl From<Errno> for IoError {
    fn from(e: Errno) -> Self {
        Self::File(e)
    }
}

#[derive(Clone, Copy)]
enum Target {
    File(FileHandle),
    Pipe(super::pipe::End),
    Channel(super::channel::End),
    Shared(u64),
    Device(Device),
    Kmsg {
        snapshot_end: u64,
    },
    #[cfg_attr(not(feature = "selftest"), allow(dead_code))]
    Bytes(&'static [u8]),
}

// PID 1 occupies a process slot. The supervisor owns no descriptors.
// Each live file has at least one slot. No heap allocation during startup,
// duplication or teardown. Only short metadata operations run with IF=0.
struct Slot {
    state: IrqLock<Option<OpenFile>>,
    // Serialize read + copyout + offset commit against seek, including
    // descriptors shared by fork. Metadata stays accessible during I/O.
    io: Mutex<()>,
}
const CAPACITY: usize = MAX_PROCS * MAX_FDS;
static FILES: [Slot; CAPACITY] = [const {
    Slot {
        state: IrqLock::new(None),
        io: Mutex::new(()),
    }
}; CAPACITY];

struct OpenFile {
    memory: Option<SharedMemory>,
    refs: usize,
    target: Target,
    status: u32,
    offset: u64,
}

pub(super) struct Descriptor {
    file: &'static Slot,
    flags: u32,
}

impl Descriptor {
    fn target(&self) -> Target {
        self.file.state.lock().as_ref().unwrap().target
    }
}

impl Clone for Descriptor {
    fn clone(&self) -> Self {
        self.file.state.lock().as_mut().unwrap().refs += 1;
        Self {
            file: self.file,
            flags: self.flags,
        }
    }
}

impl Target {
    fn release(self) {
        match self {
            Target::Channel(end) => end.close(),
            Target::Pipe(end) => end.close(),
            Target::File(handle) => runtime::close_file(handle).expect("live VFS handle"),
            _ => {}
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        let mut slot = self.file.state.lock();
        let file = slot.as_mut().unwrap();
        file.refs -= 1;
        if file.refs == 0 {
            let closed = slot.take().unwrap();
            drop(slot);
            closed.target.release();
        }
    }
}

pub(super) struct FdTable {
    grab: Option<(&'static Slot, devices::Grab)>,
    display: Option<(&'static Slot, framebuffer::Lease)>,
    output: Output,
    mode: u32,
    line: core::cell::RefCell<snake_logic::console::line::Line>,
    pub(super) terminal: usize,
    pub(super) geometry: (u16, u16),
    pub(super) poll: fn(),
    // Empty denotes the initial root without an allocation.
    pub(super) cwd: alloc::string::String,
    pub(super) limit: usize,
    slots: [Option<Descriptor>; MAX_FDS],
}

impl FdTable {
    pub(super) fn cwd(&self) -> &str {
        if self.cwd.is_empty() {
            "/"
        } else {
            &self.cwd
        }
    }
    pub(super) fn try_clone(&self) -> Result<Self, Errno> {
        let mut cwd = alloc::string::String::new();
        cwd.try_reserve_exact(self.cwd.len())
            .map_err(|_| snake_user_abi::errno::ENOMEM)?;
        cwd.push_str(&self.cwd);
        Ok(Self {
            cwd,
            grab: None,
            display: None,
            output: self.output,
            mode: self.mode,
            line: Default::default(),
            terminal: self.terminal,
            geometry: self.geometry,
            poll: self.poll,
            limit: self.limit,
            slots: self.slots.clone(),
        })
    }
}

impl FdTable {
    #[cfg(feature = "selftest")]
    pub(super) fn standard(output: Output) -> Self {
        Self::try_standard(output).expect("fixture standard descriptors")
    }

    pub(super) fn try_standard(output: Output) -> Result<Self, Errno> {
        let mut table = Self {
            grab: None,
            display: None,
            output,
            terminal: 0,
            mode: 0,
            line: Default::default(),
            poll: || {},
            geometry: (0, 0),
            cwd: alloc::string::String::new(),
            limit: MAX_FDS,
            slots: [const { None }; MAX_FDS],
        };
        for mode in [O_RDONLY, O_WRONLY, O_WRONLY] {
            table.install(Target::Device(Device::Console), mode)?;
        }
        Ok(table)
    }

    // The caller validates open flags against the backend before installation.
    fn install(&mut self, target: Target, flags: u32) -> Result<i32, Errno> {
        self.install_at(target, flags, 0)
    }

    fn install_at(&mut self, target: Target, flags: u32, offset: u64) -> Result<i32, Errno> {
        let fd = self.slots[..self.limit]
            .iter()
            .position(Option::is_none)
            .ok_or(EMFILE)?;
        for file in &FILES {
            let mut slot = file.state.lock();
            if slot.is_none() {
                *slot = Some(OpenFile {
                    refs: 1,
                    memory: None,
                    target,
                    status: flags & (O_ACCMODE | O_APPEND | O_NONBLOCK),
                    offset,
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

    // Discard every alias, including inherited descriptors above a lowered
    // soft limit. Explicit grants via recv_fd remain possible afterwards.
    pub(super) fn drop_privileged(&mut self) {
        self.grab = None;
        self.display = None;
        for slot in &mut self.slots {
            let privileged = slot.as_ref().is_some_and(|desc| {
                let state = desc.file.state.lock();
                let file = state.as_ref().unwrap();
                match file.target {
                    Target::Kmsg { .. }
                    | Target::Device(Device::Kmsg | Device::Input | Device::Framebuffer) => true,
                    Target::File(_) => file.status & O_ACCMODE != O_RDONLY,
                    _ => false,
                }
            });
            if privileged {
                *slot = None;
            }
        }
    }

    pub(super) fn open(
        &mut self,
        account: crate::task::process::Account,
        path: &str,
        flags: u32,
    ) -> Result<i32, Errno> {
        use snake_user_abi::errno::{EISDIR, ENOENT};
        let stat = match runtime::user_stat(account.id(), path, false) {
            Ok(stat) if stat.kind == FileKind::Directory => return Err(EISDIR),
            Ok(stat) => Some(stat),
            Err(e) if e.kind() == crate::error::Kind::Missing => None,
            Err(e) => return Err(fs_errno(e.kind())),
        };
        let mode = flags & O_ACCMODE;
        let known = O_ACCMODE | O_APPEND | O_CREATE | O_EXCL | O_TRUNC | O_CLOEXEC | O_NONBLOCK;
        if flags & !known != 0
            || mode == O_ACCMODE
            || (flags & O_EXCL != 0 && flags & O_CREATE == 0)
            || (mode == O_RDONLY && flags & (O_APPEND | O_TRUNC) != 0)
        {
            return Err(EINVAL);
        }
        if account == crate::task::process::Account::Guest {
            use snake_user_abi::errno::EACCES;
            match stat.map(|s| s.kind) {
                Some(FileKind::Device(Device::Console | Device::Null)) => {}
                Some(FileKind::Device(_)) => return Err(EACCES),
                _ => {}
            }
        }
        if let Some(FileKind::Device(device)) = stat.map(|s| s.kind) {
            if flags & (O_CREATE | O_TRUNC) != 0
                || (matches!(device, Device::Input | Device::Kmsg) && mode != O_RDONLY)
            {
                return Err(EINVAL);
            }
            if device == Device::Kmsg {
                let (start, snapshot_end) = crate::log::bounds();
                return self.install_at(Target::Kmsg { snapshot_end }, flags, start);
            }
            return self.install(Target::Device(device), flags);
        }
        let access = OpenFlags {
            read: mode != O_WRONLY,
            write: mode != O_RDONLY,
            create: flags & O_CREATE != 0,
            truncate: flags & O_TRUNC != 0,
        };
        if stat.is_none() && !access.create {
            return Err(ENOENT);
        }
        if self.slots[..self.limit].iter().all(Option::is_some) {
            return Err(EMFILE);
        }
        let handle = runtime::open_checked(account.id(), path, access, flags & O_EXCL != 0)
            .map_err(|e| fs_errno(e.kind()))?;
        self.install(Target::File(handle), flags).inspect_err(|_| {
            runtime::close_file(handle).expect("uninstalled VFS handle");
        })
    }

    pub(super) fn pair(
        &mut self,
        channel: bool,
        flags: u32,
        space: &mut crate::mm::address_space::AddressSpace,
        out: u64,
    ) -> Result<i64, IoError> {
        if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL.into());
        }
        if self.slots[..self.limit]
            .iter()
            .filter(|d| d.is_none())
            .count()
            < 2
        {
            return Err(EMFILE.into());
        }
        let [(first, left), (second, right)] = if channel {
            super::channel::create()?.map(|end| (Target::Channel(end), O_RDWR))
        } else {
            let [r, w] = super::pipe::create()?;
            [(Target::Pipe(r), O_RDONLY), (Target::Pipe(w), O_WRONLY)]
        };
        // Queued descriptors can outlive the sender's slot. The global
        // open-description pool can therefore fill before the local table.
        let a = self.install(first, flags | left).inspect_err(|_| {
            first.release();
            second.release();
        })?;
        let b = match self.install(second, flags | right) {
            Ok(b) => b,
            Err(e) => {
                second.release();
                self.close(a)?;
                return Err(e.into());
            }
        };
        let mut pair = [0; 8];
        pair[..4].copy_from_slice(&a.to_le_bytes());
        pair[4..].copy_from_slice(&b.to_le_bytes());
        if let Err(e) = space.write_record(out, &pair) {
            self.close(a)?;
            self.close(b)?;
            return Err(IoError::UserCopy(e));
        }
        Ok(0)
    }

    pub(super) fn shm_create(&mut self, len: u64) -> Result<i64, Errno> {
        let memory = SharedMemory::new(len)?;
        let fd = self.install(Target::Shared(len), O_RDWR | O_CLOEXEC)?;
        self.get(fd)?.file.state.lock().as_mut().unwrap().memory = Some(memory);
        Ok(fd as i64)
    }

    pub(super) fn pass_fd(
        &mut self,
        pid: i64,
        probe: bool,
        fd: i32,
        source: Option<i32>,
    ) -> Result<i64, IoError> {
        let Target::Channel(end) = self.target(fd)? else {
            return Err(EINVAL.into());
        };
        let nonblock = probe || self.fcntl(fd, F_GETFL, 0)? as u32 & O_NONBLOCK != 0;
        if let Some(source) = source {
            let desc = self.get(source)?;
            // Never queue another endpoint: cycles would prevent last-close.
            if !matches!(desc.target(), Target::File(_) | Target::Shared(_)) {
                return Err(snake_user_abi::errno::EPERM.into());
            }
            return end.send_fd(pid, nonblock, desc);
        }
        let index = self.slots[..self.limit]
            .iter()
            .position(Option::is_none)
            .ok_or(EMFILE)?;
        let dest = &mut self.slots[index];
        end.recv_fd(pid, nonblock, dest)?;
        dest.as_mut().unwrap().flags = O_CLOEXEC;
        Ok(index as i64)
    }

    fn target(&self, fd: i32) -> Result<Target, Errno> {
        Ok(self.get(fd)?.target())
    }

    // USB/PS2 and the diagnostic ring still need a thread-context pump.
    pub(super) fn needs_pump(&self, fd: i32) -> bool {
        matches!(
            self.target(fd),
            Ok(Target::Device(Device::Input | Device::Console) | Target::Kmsg { .. })
        )
    }

    pub(super) fn ready(&self, pid: i64, fd: i32, events: u16) -> u16 {
        if fd < 0 {
            return 0;
        }
        let Ok(desc) = self.get(fd) else {
            return POLLNVAL;
        };
        match desc.target() {
            Target::Pipe(end) => end.ready(events),
            Target::Channel(end) => end.ready(events),
            Target::Shared(_) => 0,
            Target::Kmsg { .. } => {
                let (offset, status) = {
                    let slot = desc.file.state.lock();
                    let file = slot.as_ref().unwrap();
                    (file.offset, file.status)
                };
                if status & O_NONBLOCK == 0 || offset < crate::log::bounds().1 {
                    events & POLLIN
                } else {
                    0
                }
            }
            Target::Device(d) => {
                let mut ready = devices::ready(pid, d, events, self.reader(desc.file));
                if d == Device::Console
                    && events & POLLCHILD != 0
                    && crate::task::process::child_ready(pid)
                {
                    ready |= POLLCHILD;
                }
                ready
            }
            _ => events & (POLLIN | POLLOUT),
        }
    }

    pub(super) fn ioctl(
        &mut self,
        pid: i64,
        fd: i32,
        request: u32,
        arg: u64,
        space: &mut crate::mm::address_space::AddressSpace,
    ) -> Result<i64, IoError> {
        use snake_user_abi::errno::{ENOTTY, EPERM};
        let desc = self.get(fd)?;
        let file = desc.file;
        let target = desc.target();
        if matches!(request, IOCTL_TTY_GETMODE | IOCTL_TTY_SETMODE) {
            if !matches!(target, Target::Device(Device::Console)) {
                return Err(ENOTTY.into());
            }
            if request == IOCTL_TTY_GETMODE {
                return Ok(self.mode as i64);
            }
            if arg & !u64::from(TTY_ICANON | TTY_ECHO) != 0 {
                return Err(EINVAL.into());
            }
            let mode = arg as u32;
            if (self.mode ^ mode) & TTY_ICANON != 0 {
                *self.line.get_mut() = Default::default();
            }
            self.mode = mode;
            return Ok(0);
        }
        if request == IOCTL_TTY_FLUSH_INPUT {
            if !matches!(target, Target::Device(Device::Console)) {
                return Err(ENOTTY.into());
            }
            if crate::task::process::account(pid) != crate::task::process::Account::Root {
                return Err(EPERM.into());
            }
            if arg != 0 {
                return Err(EINVAL.into());
            }
            devices::flush_input(self.terminal, self.poll);
            *self.line.get_mut() = Default::default();
            return Ok(0);
        }
        if request == IOCTL_TTY_BIND {
            if !matches!(target, Target::Device(Device::Console)) {
                return Err(ENOTTY.into());
            }
            if pid != 1 {
                return Err(EPERM.into());
            }
            if !(1..=TTY_COUNT as u64).contains(&arg) {
                return Err(EINVAL.into());
            }
            if self.grab.is_some() || self.display.is_some() {
                return Err(snake_user_abi::errno::EBUSY.into());
            }
            *self.line.get_mut() = Default::default();
            self.terminal = arg as usize - 1;
            devices::enable(self.terminal);
            return Ok(0);
        }
        if matches!(
            (target, request),
            (Target::Device(Device::Input), IOCTL_INPUT_GRAB)
                | (Target::Device(Device::Framebuffer), IOCTL_FB_ACQUIRE)
        ) && !crate::task::process::allow_input(pid)
        {
            return Err(EPERM.into());
        }
        if matches!(target, Target::Device(Device::Input)) && request == IOCTL_INPUT_GRAB {
            if !self.reader(file).owner {
                self.grab = Some((file, devices::Grab::acquire(self.poll, self.terminal)?));
            }
            return Ok(0);
        }
        if !matches!(target, Target::Device(Device::Framebuffer)) {
            let bytes = self.tty(fd, request)?;
            space.write_record(arg, &bytes).map_err(IoError::UserCopy)?;
            return Ok(0);
        }
        match request {
            IOCTL_FB_GETINFO => framebuffer::info(space, arg),
            IOCTL_FB_ACQUIRE => {
                if file.state.lock().as_ref().unwrap().status & O_ACCMODE == O_RDONLY {
                    return Err(EBADF.into());
                }
                if self.owns(file) {
                    return Ok(0);
                }
                self.display = Some((file, devices::acquire_display(self.terminal)?));
                Ok(0)
            }
            IOCTL_FB_PRESENT if self.owns(file) => {
                self.display.as_ref().unwrap().1.present(space, arg)
            }
            IOCTL_FB_PRESENT => Err(EPERM.into()),
            _ => Err(ENOTTY.into()),
        }
    }

    fn reader(&self, file: &Slot) -> devices::Reader<'_> {
        devices::Reader {
            output: self.output,
            mode: self.mode,
            line: &self.line,
            poll: self.poll,
            terminal: self.terminal,
            owner: self
                .grab
                .as_ref()
                .is_some_and(|(owner, _)| core::ptr::eq(*owner, file)),
        }
    }

    fn owns(&self, file: &Slot) -> bool {
        self.display
            .as_ref()
            .is_some_and(|(owner, _)| core::ptr::eq(*owner, file))
    }

    fn release_if_closed(&mut self) {
        if self.grab.is_some()
            && !self
                .slots
                .iter()
                .flatten()
                .any(|d| self.reader(d.file).owner)
        {
            self.grab = None;
        }
        if self.display.is_some() && !self.slots.iter().flatten().any(|d| self.owns(d.file)) {
            self.display = None;
        }
    }

    fn tty(&self, fd: i32, request: u32) -> Result<[u8; 4], Errno> {
        if !matches!(self.target(fd)?, Target::Device(Device::Console))
            || request != IOCTL_TTY_GETSIZE
        {
            return Err(snake_user_abi::errno::ENOTTY);
        }
        let (rows, cols) = self.geometry;
        Ok((u32::from(rows) | (u32::from(cols) << 16)).to_le_bytes())
    }

    pub(super) fn sync(&self, fd: i32) -> Result<i64, Errno> {
        if let Target::File(h) = self.target(fd)? {
            runtime::sync_file(h).map_err(|e| fs_errno(e.kind()))?;
        }
        Ok(0)
    }

    pub(super) fn metadata(&self, fd: i32) -> Result<(u64, u32, Option<u32>), Errno> {
        Ok(match self.target(fd)? {
            Target::Pipe(_) | Target::Channel(_) => (0, FT_PIPE, None),
            Target::Kmsg { .. } | Target::Device(_) => (0, FT_CHARDEV, None),
            Target::Shared(len) => (len, FT_FILE, None),
            Target::Bytes(b) => (b.len() as u64, FT_FILE, None),
            Target::File(h) => {
                let (size, mode) = runtime::handle_info(h).map_err(|e| fs_errno(e.kind()))?;
                (size, FT_FILE, mode)
            }
        })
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
        self.release_if_closed();
        Ok(0)
    }

    pub(super) fn dup2(&mut self, old: i32, new: i32) -> Result<i64, Errno> {
        let source = self.get(old)?;
        if old != new {
            if new as usize >= self.limit {
                return Err(EBADF);
            }
            let mut copy = source.clone();
            copy.flags = 0;
            *self.slots.get_mut(new as usize).ok_or(EBADF)? = Some(copy);
            self.release_if_closed();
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
            F_GETFL => return Ok(desc.file.state.lock().as_ref().unwrap().status as i64),
            F_SETFL => {
                let mut slot = desc.file.state.lock();
                let file = slot.as_mut().unwrap();
                file.status = (file.status & !O_NONBLOCK) | (arg & O_NONBLOCK);
            }
            _ => return Err(EINVAL),
        }
        Ok(0)
    }

    pub(super) fn flock(&self, fd: i32, mode: u32) -> Result<i64, Errno> {
        let Target::File(h) = self.get(fd)?.target() else {
            return Err(EINVAL);
        };
        if !matches!(mode, LOCK_UN | LOCK_SH | LOCK_EX) {
            return Err(EINVAL);
        }
        if runtime::try_lock(h, mode).map_err(|e| fs_errno(e.kind()))? {
            Ok(0)
        } else {
            Err(snake_user_abi::errno::EAGAIN)
        }
    }

    pub(super) fn map_file(
        &self,
        space: &mut crate::mm::address_space::AddressSpace,
        fd: i32,
        offset: u64,
        len: u64,
        prot: u32,
    ) -> Result<i64, Errno> {
        use snake_user_abi::layout::{MAX_USER_IMAGE, PAGE_SIZE};
        if len == 0
            || len > MAX_USER_IMAGE
            || !offset.is_multiple_of(PAGE_SIZE)
            || prot & PROT_READ == 0
            || prot & !(PROT_READ | PROT_WRITE) != 0
        {
            return Err(EINVAL);
        }
        let h = {
            let state = self.get(fd)?.file.state.lock();
            let file = state.as_ref().unwrap();
            if let Some(memory) = &file.memory {
                let range = memory.range(offset, len)?;
                drop(state);
                return space.map_shared(range, prot);
            }
            let Target::File(h) = file.target else {
                return Err(EINVAL);
            };
            if file.status & O_ACCMODE == O_WRONLY {
                return Err(EBADF);
            }
            h
        };
        let bytes = runtime::snapshot(h, offset, len as usize).map_err(|e| fs_errno(e.kind()))?;
        space.map_snapshot(&bytes, prot)
    }

    pub(super) fn seek(&self, fd: i32, delta: i64, whence: u32) -> Result<i64, Errno> {
        let slot = self.get(fd)?.file;
        let _io = slot.io.lock();
        if !matches!(whence, SEEK_SET | SEEK_CUR | SEEK_END) {
            return Err(EINVAL);
        }
        let (target, offset) = {
            let state = slot.state.lock();
            let file = state.as_ref().unwrap();
            (file.target, file.offset)
        };
        let size = match target {
            Target::Shared(_)
            | Target::Kmsg { .. }
            | Target::Pipe(_)
            | Target::Channel(_)
            | Target::Device(_) => return Err(ESPIPE),
            Target::Bytes(bytes) => bytes.len() as u64,
            Target::File(h) if whence == SEEK_END => {
                runtime::size(h).map_err(|e| fs_errno(e.kind()))?
            }
            Target::File(_) => 0,
        };
        let next = seek_position(offset, size, delta, whence)?;
        slot.state.lock().as_mut().unwrap().offset = next as u64;
        Ok(next)
    }

    #[cfg(feature = "selftest")]
    pub(super) fn input(&mut self, bytes: &'static [u8]) -> Result<i32, Errno> {
        self.install(Target::Bytes(bytes), O_RDONLY)
    }

    pub(super) fn read(
        &self,
        probe: bool,
        pid: i64,
        fd: i32,
        space: &mut crate::mm::address_space::AddressSpace,
        addr: u64,
        len: u64,
    ) -> Result<i64, IoError> {
        use snake_user_abi::errno::EFAULT;
        let desc = self.get(fd)?;
        let io = desc.file.io.lock();
        let (target, offset, status) = {
            let slot = desc.file.state.lock();
            let file = slot.as_ref().unwrap();
            if file.status & O_ACCMODE == O_WRONLY {
                return Err(EBADF.into());
            }
            (file.target, file.offset, file.status)
        };
        if len == 0 {
            return Ok(0);
        }
        addr.checked_add(len).ok_or(EFAULT)?;
        let mut buf = [0; 512];
        let bytes = match target {
            Target::Shared(_) => return Err(EBADF.into()),
            Target::Channel(end) => {
                drop(io);
                return end.receive(
                    pid,
                    probe || status & O_NONBLOCK != 0,
                    space,
                    addr,
                    len as usize,
                );
            }
            Target::Pipe(end) => {
                drop(io);
                return end.transfer(
                    pid,
                    probe || status & O_NONBLOCK != 0,
                    space,
                    addr,
                    len as usize,
                );
            }
            Target::File(handle) => {
                let limit = buf.len().min(len as usize);
                let n = runtime::read_at(handle, offset, &mut buf[..limit])
                    .map_err(|e| fs_errno(e.kind()))?;
                &buf[..n]
            }
            Target::Bytes(data) => {
                let tail = data.get(offset as usize..).unwrap_or_default();
                &tail[..tail.len().min(len as usize).min(4096)]
            }
            Target::Kmsg { snapshot_end } => {
                let follow = status & O_NONBLOCK != 0;
                let end = if follow { u64::MAX } else { snapshot_end };
                let limit = buf.len().min(len as usize);
                // Copy only into the kernel bounce buffer while holding the
                // log guard. User faults must not consume successful reads.
                match crate::log::read(offset, end, &mut buf[..limit]) {
                    Ok(0) if follow => return Err(snake_user_abi::errno::EAGAIN.into()),
                    Ok(n) => &buf[..n],
                    Err(resume) => {
                        desc.file.state.lock().as_mut().unwrap().offset = resume;
                        return Err(snake_user_abi::errno::EIO.into());
                    }
                }
            }
            Target::Device(device) => {
                drop(io);
                return super::devices::read(
                    pid,
                    device,
                    probe || status & O_NONBLOCK != 0,
                    self.reader(desc.file),
                    space,
                    addr,
                    len,
                );
            }
        };
        if bytes.is_empty() {
            return Ok(0);
        }
        let done = space.copy_to_user(addr, bytes).map_err(IoError::UserCopy)?;
        desc.file.state.lock().as_mut().unwrap().offset += done as u64;
        Ok(done as i64)
    }

    pub(super) fn write(
        &self,
        probe: bool,
        pid: i64,
        fd: i32,
        space: &mut crate::mm::address_space::AddressSpace,
        addr: u64,
        len: u64,
    ) -> Result<i64, IoError> {
        let slot = self.get(fd)?.file;
        let _io = slot.io.lock();
        let (target, offset, status) = {
            let state = slot.state.lock();
            let file = state.as_ref().unwrap();
            (file.target, file.offset, file.status)
        };
        if status & O_ACCMODE == O_RDONLY {
            return Err(EBADF.into());
        }
        if len == 0 {
            return Ok(0);
        }
        addr.checked_add(len).ok_or(snake_user_abi::errno::EFAULT)?;
        if let Target::Channel(end) = target {
            drop(_io);
            return end.send(
                pid,
                probe || status & O_NONBLOCK != 0,
                space,
                addr,
                len as usize,
            );
        }
        if let Target::Pipe(end) = target {
            drop(_io);
            return end.transfer(
                pid,
                probe || status & O_NONBLOCK != 0,
                space,
                addr,
                len as usize,
            );
        }
        if matches!(
            target,
            Target::Device(Device::Framebuffer) | Target::Shared(_)
        ) {
            return Err(EBADF.into());
        }
        let mut buf = [0; 512];
        let limit = if matches!(target, Target::Device(Device::Console)) {
            128
        } else {
            buf.len()
        };
        let n = space
            .copy_from_user(addr, &mut buf[..limit.min(len as usize)])
            .map_err(IoError::UserCopy)?;
        match target {
            Target::File(h) => {
                let (next, written) =
                    runtime::write_at(h, offset, status & O_APPEND != 0, &buf[..n])
                        .map_err(|e| fs_errno(e.kind()))?;
                slot.state.lock().as_mut().unwrap().offset = next;
                Ok(written as i64)
            }
            Target::Device(Device::Console) => {
                let mut used = 0;
                for i in 0..n {
                    if matches!(buf[i], 8..=10 | 13 | 27 | 32..=255) {
                        buf[used] = buf[i];
                        used += 1;
                    }
                }
                (self.output)(self.terminal, &buf[..used]);
                Ok(n as i64)
            }
            Target::Device(Device::Null) => Ok(n as i64),
            Target::Pipe(_)
            | Target::Channel(_)
            | Target::Shared(_)
            | Target::Kmsg { .. }
            | Target::Device(Device::Input | Device::Framebuffer | Device::Kmsg)
            | Target::Bytes(_) => Err(EBADF.into()),
        }
    }

    // Called only after a replacement image has been prepared successfully.
    pub(super) fn close_on_exec(&mut self) {
        self.grab = None;
        self.display = None;
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(|d| d.flags & O_CLOEXEC != 0) {
                *slot = None;
            }
        }
    }
}

#[cfg(feature = "selftest")]
pub(super) fn selftest() {
    use snake_user_abi::errno::EOVERFLOW;
    let mut parent = FdTable::standard(|_, _| {});
    let flags = O_RDWR | O_CREATE | O_TRUNC | O_CLOEXEC | O_APPEND;
    let fd = parent.install(Target::Bytes(&[0; 30]), flags).unwrap();
    assert_eq!(fd, 3);
    let shared = parent.get(fd).unwrap().file;
    let mut child = parent.try_clone().unwrap();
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
    assert_eq!(child.install(Target::Bytes(&[0; 30]), O_RDONLY), Ok(fd));
    assert_eq!(child.seek(fd, 0, SEEK_CUR), Ok(0));
    for i in 4..MAX_FDS {
        child.dup2(1, i as i32).unwrap();
    }
    assert_eq!(child.install(Target::Bytes(&[]), 0), Err(EMFILE));
    assert!(shared.state.lock().is_some());
    drop(child);
    assert!(shared.state.lock().is_none());
}

#[cfg(feature = "selftest")]
pub(super) fn counts() -> (usize, usize) {
    let mut files = 0;
    let mut refs = 0;
    for slot in &FILES {
        if let Some(file) = slot.state.lock().as_ref() {
            files += 1;
            refs += file.refs;
        }
    }
    (files, refs)
}

#[cfg(feature = "selftest")]
pub(super) fn assert_idle() {
    super::pipe::assert_idle();
    super::channel::assert_idle();
    assert_eq!(counts(), (0, 0));
}
