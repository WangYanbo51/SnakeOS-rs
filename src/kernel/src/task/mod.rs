//! Kernel threads, scheduling, synchronization primitives and timers.

pub(crate) mod process;
pub mod sync;
pub mod thread;
pub mod time;
pub(crate) mod user;
