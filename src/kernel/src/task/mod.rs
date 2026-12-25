//! Kernel threads, scheduling, synchronization primitives and timers.

#[cfg(feature = "selftest")] // isolated page-fault and process-table probes
pub mod process;
pub mod sync;
pub mod thread;
pub mod time;
pub mod user;
