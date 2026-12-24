//! Kernel threads, scheduling, synchronization primitives and timers.

#[cfg_attr(not(feature = "selftest"), allow(dead_code))] // scheduler integration pending
pub mod process;
pub mod sync;
pub mod thread;
pub mod time;
#[cfg(feature = "selftest")]
pub mod user;
