//! Built-in driver registry (stage 4c / 5b).
//!
//! `register_all` is called before `device::init`, so the device model can bind
//! each enumerated function to its driver. `selftest` runs after
//! `device::selftest` and exercises real device interrupt delivery (MSI).
//! `init` brings up drivers that need a thread context with interrupts
//! enabled; it runs after the self-tests, which expect an empty vector pool.

pub mod edu;
pub mod xhci;

use crate::device;
use crate::error::Result;

/// Register every built-in driver (names must be unique in the registry).
pub fn register_all() -> Result<()> {
    device::register_driver(edu::DRIVER)?;
    device::register_driver(xhci::DRIVER)?;
    Ok(())
}

/// Device-level self-test: MSI delivery through QEMU `edu`, MSI-X table
/// programming on the first unbound MSI-X capable device.
pub fn selftest() -> Result<()> {
    edu::selftest()
}

/// Start drivers that were only probed (PCI-level) during `device::init`.
/// Runs from thread context with interrupts enabled, after the self-tests.
pub fn init() -> Result<()> {
    xhci::init()
}
