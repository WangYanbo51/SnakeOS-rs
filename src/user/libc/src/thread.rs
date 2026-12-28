//! Native SnakeOS threads. FS:0 contains the address of the TLS page.
use super::{
    call, call5,
    layout::{PAGE_SIZE, USER_STACK_SIZE},
    syscall::*,
    types::*,
    Errno,
};
const LEN: u64 = USER_STACK_SIZE + 2 * PAGE_SIZE;

pub fn id() -> Result<u64, Errno> {
    // SAFETY: no arguments.
    unsafe { call(SYS_GETTID, 0, 0, 0) }
}

/// # Safety
/// Keep the TLS block alive until replaced or the thread terminates.
/// A zero base disables TLS.
pub unsafe fn set_tls(base: u64) -> Result<(), Errno> {
    unsafe { call(SYS_SET_TLS, base, 0, 0) }.map(|_| ())
}

/// # Safety
/// The current thread must have an initialized TLS page.
pub unsafe fn tls() -> *mut u64 {
    let ptr: *mut u64;
    unsafe {
        core::arch::asm!("mov {}, fs:[0]",out(reg) ptr,options(nostack,readonly,preserves_flags))
    };
    ptr
}

#[must_use = "join the worker to release its stack and TLS"]
pub struct JoinHandle {
    tid: u64,
    base: u64,
}
impl JoinHandle {
    pub fn id(&self) -> u64 {
        self.tid
    }
    pub fn join(self) -> Result<u32, Errno> {
        // SAFETY: only the spawning handle owns the mapping. The kernel
        // has discarded the worker context before join succeeds.
        unsafe {
            let value = call(SYS_THREAD_JOIN, self.tid, 0, 0)?;
            super::munmap(self.base, LEN)?;
            Ok(value as u32)
        }
    }
}

extern "C" fn start(address: usize, arg: usize) -> ! {
    // SAFETY: spawn passed a static Rust function with this exact signature.
    let entry: fn(usize) -> u32 = unsafe { core::mem::transmute(address) };
    exit(entry(arg))
}

/// On the main thread, terminate the process with the low byte of code.
pub fn exit(code: u32) -> ! {
    // SAFETY: scalar argument. Only worker threads may terminate separately.
    let _ = unsafe { call(SYS_THREAD_EXIT, code as u64, 0, 0) };
    super::exit(code as u8)
}

/// Start a worker with a guard page, a private stack and a zeroed TLS page.
/// The handle must be joined. Dropping it leaves resources until process exit.
pub fn spawn(entry: fn(usize) -> u32, arg: usize) -> Result<JoinHandle, Errno> {
    let flags = MAP_ANONYMOUS | MAP_PRIVATE;
    // SAFETY: reserve a fresh interval. Only the guard is remapped.
    // Before publication no other thread is using the allocated range.
    unsafe {
        let base = super::mmap(0, LEN, PROT_READ | PROT_WRITE, flags)?;
        let top = base + LEN - PAGE_SIZE;
        let result = (|| {
            super::mmap(base, PAGE_SIZE, 0, flags | MAP_FIXED)?;
            (top as *mut u64).write(top);
            call5(
                SYS_THREAD_CREATE,
                start as *const () as u64,
                top,
                top,
                entry as usize as u64,
                arg as u64,
            )
        })();
        match result {
            Ok(tid) => Ok(JoinHandle { tid, base }),
            Err(e) => {
                let _ = super::munmap(base, LEN);
                Err(e)
            }
        }
    }
}
