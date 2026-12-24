//! Built-in driver registry (stage 4c / 5b).
//!
//! `register_all` is called before `device::init`, so the device model can bind
//! each enumerated function to its driver. `selftest` runs after
//! `device::selftest` and exercises real device interrupt delivery (MSI).
//! `init` brings up drivers that need a thread context with interrupts
//! enabled; it runs after the self-tests, which expect an empty vector pool.
//!
//! `pci` (bus enumeration) and `device` (device model) live here too because
//! they form the device/driver layer shared by every concrete driver.

pub mod ahci;
pub mod device;
/// QEMU `edu` test device: development-only (self-tests and DMA round-trips),
/// never registered in production builds.
#[cfg(feature = "selftest")]
pub mod edu;
pub mod nvme;
pub mod pci;
pub mod xhci;

#[cfg(feature = "selftest")]
use crate::error::Error;
use crate::error::Result;

/// Register every built-in driver (names must be unique in the registry).
pub fn register_all() -> Result<()> {
    #[cfg(feature = "selftest")]
    device::register_driver(edu::DRIVER)?;
    device::register_driver(nvme::DRIVER)?;
    device::register_driver(ahci::DRIVER)?;
    device::register_driver(xhci::DRIVER)?;
    Ok(())
}

/// Device-level self-test: MSI delivery through QEMU `edu`, MSI-X table
/// programming on the first unbound MSI-X capable device, plus the xHCI
/// protocol-helper checks (interval exponents, HID setup packets).
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    edu::selftest()?;
    // Real DMA round-trip through QEMU edu (skipped if absent). The pool
    // snapshot proves the transfer returned every page and DMA buffer.
    let before = crate::mm::dma::pool_snapshot()?;
    edu::dma_selftest()?;
    if crate::mm::dma::pool_snapshot()? != before {
        return Err(Error::corrupt("dma: pool not balanced after edu DMA test"));
    }
    xhci::selftest()
}

/// Start drivers that were only probed (PCI-level) during `device::init`.
/// Runs from thread context with interrupts enabled, after the self-tests.
/// Drivers are started through the callbacks registered in their `Driver`
/// descriptor, ordered by explicit phase (`START_PHASE_STORAGE` before
/// `START_PHASE_INPUT`); no driver name is hard-coded here.
pub fn init() -> Result<()> {
    let mut drivers = device::drivers_snapshot();
    drivers.sort_by_key(|d| d.start_phase);
    for d in drivers {
        if let Some(start) = d.start_thread {
            start()?;
        }
    }
    Ok(())
}

/// Poll input-producing drivers from thread context (xHCI HID interrupt-IN
/// completions). The kernel host calls this when the unified input ring is
/// empty; decoded reports are pushed into that same ring. Returns the number
/// of controller events processed.
pub fn poll() -> usize {
    device::poll_drivers()
}
