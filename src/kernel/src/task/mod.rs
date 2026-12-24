//! Kernel threads, scheduling, synchronization primitives and timers.

#[cfg(feature = "selftest")]
pub mod process;
pub mod sync;
pub mod thread;
pub mod time;
