//! Built-in driver registry (stage 4c).
//!
//! `register_all` is called before `device::init`, so the device model can bind
//! each enumerated function to its driver. `selftest` runs after
//! `device::selftest` and exercises real device interrupt delivery (MSI).

pub mod edu;

use crate::device;

/// Register every built-in driver (names must be unique in the registry).
pub fn register_all() -> Result<(), &'static str> {
    device::register_driver(edu::DRIVER)?;
    Ok(())
}

/// Device-level self-test: MSI delivery through QEMU `edu`, MSI-X table
/// programming on the first MSI-X capable device.
pub fn selftest() -> Result<(), &'static str> {
    edu::selftest()
}
