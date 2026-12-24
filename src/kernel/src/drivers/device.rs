//! Device model, driver matching and resource distribution (stage 4b).
//!
//! Sits on top of the PCI enumeration in `pci.rs` and turns every enumerated
//! function into a `Device` that carries its distributed resources:
//! - MMIO BARs are mapped into the vmem MMIO window as UC / RW / NX,
//! - I/O BARs are recorded as port ranges (x86 port I/O needs no mapping),
//! - MSI vectors come from the 16-entry pool (48..=63) owned by `interrupts`.
//!
//! Drivers register a `MatchRule` (`vendor:device` exact or `class:subclass`)
//! plus a `probe` callback. `init()` takes ownership of the enumerated
//! `Vec<PciDevice>`, walks every function once and binds the first matching
//! driver; a failing probe leaves the device in `Failed` state without
//! disturbing the remaining devices.
//!
//! **Driver-private data:** each `Device` carries a typed, driver-owned slot
//! ([`Device::set_driver_data`] / [`Device::driver_data`] /
//! [`Device::driver_data_mut`], plus the table-level [`with_driver_data`] and
//! [`with_driver_data_mut`]). A driver's `probe` attaches its per-instance
//! descriptor and later runtime state there, so every instance is owned by its
//! device instead of living in ad-hoc driver globals. Drivers that can bind
//! more than one function (NVMe, AHCI, xHCI) enumerate all bound instances
//! through the device table in the same way.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::cpu;
use crate::arch::interrupts;
use crate::arch::vmem::{self, MapFlags, MemType};
use crate::drivers::pci::{self, PciAddr, PciDevice};
use crate::error::{Error, Result};
use crate::kprintln;
use crate::mm::heap;
use crate::task::sync::SpinLock;
use crate::task::thread;
use crate::task::time;

/// One mapped MMIO BAR window.
#[derive(Clone, Copy)]
pub struct MmioRegion {
    /// BAR index (0..5) inside the function's configuration header.
    pub bar: u8,
    /// Physical base programmed into the BAR (kept for mapping checks).
    #[allow(dead_code)]
    pub phys: u64,
    /// Virtual address returned by `vmem::map_mmio` (UC, RW, NX).
    pub va: u64,
    /// Window size in bytes (power of two).
    pub len: u64,
}

/// One I/O BAR port range (recorded for diagnostics and selftests).
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct IoRegion {
    pub bar: u8,
    pub base: u16,
    pub len: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    /// No registered driver matched the device.
    Unbound,
    /// A driver matched and its probe succeeded.
    Bound,
    /// A driver matched but its probe returned an error.
    Failed,
}

/// A PCI function together with the resources distributed to it.
pub struct Device {
    pub pci: PciAddr,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    /// Human-readable class name (e.g. "ahci", "display", "host-bridge").
    pub name: &'static str,
    /// Name of the bound driver, if any.
    pub driver: Option<&'static str>,
    pub mmio: Vec<MmioRegion>,
    pub io: Vec<IoRegion>,
    #[cfg(feature = "selftest")]
    pub vector: Option<u8>,
    pub state: DeviceState,
    /// Driver-private instance state attached by the bound driver's probe.
    driver_data: Option<Box<dyn Any + Send>>,
}

impl Device {
    /// Virtual address of the mapping for BAR `bar`, if it was distributed.
    pub fn find_mmio(&self, bar: u8) -> Option<&MmioRegion> {
        self.mmio.iter().find(|m| m.bar == bar)
    }

    /// Attach driver-private instance state, replacing any previous value.
    pub fn set_driver_data<T: Send + 'static>(&mut self, data: T) {
        self.driver_data = Some(Box::new(data));
    }

    /// Driver-private instance state, if the bound driver attached state of
    /// this type.
    pub fn driver_data<T: 'static>(&self) -> Option<&T> {
        self.driver_data.as_ref()?.downcast_ref::<T>()
    }

    /// Mutable access to the driver-private instance state.
    pub fn driver_data_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.driver_data.as_mut()?.downcast_mut::<T>()
    }
}

/// How a driver selects the devices it can drive.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MatchRule {
    /// Exact `vendor:device` pair (used by the selftest-only `edu` driver).
    #[allow(dead_code)]
    VendorDevice(u16, u16),
    /// `class:subclass` wildcard: matches any vendor/device of that class
    /// (used by the device-model selftest).
    #[allow(dead_code)]
    Class(u8, u8),
    /// `class:subclass` plus programming interface (e.g. xHCI 0c:03:30).
    ClassProgIf(u8, u8, u8),
}

/// Statistics snapshot for the status screen.
#[derive(Clone, Copy)]
pub struct DeviceStats {
    pub total: usize,
    pub bound: usize,
    pub mmio_regions: usize,
    pub io_regions: usize,
    pub vectors_in_use: u32,
}

/// Lifecycle phase for thread-context driver bring-up (`drivers::init`).
/// Lower phases start first; drivers registered in the same phase keep their
/// registration order.
///
/// `START_PHASE_NONE` is the default for drivers with no thread-context start
/// callback (e.g. the selftest-only `edu` driver); it is part of the public
/// descriptor vocabulary even when a production build registers none.
#[allow(dead_code)]
pub const START_PHASE_NONE: u8 = 0;
pub const START_PHASE_STORAGE: u8 = 1;
pub const START_PHASE_INPUT: u8 = 2;

/// A registered driver: match rule, probe callback and optional thread-context
/// lifecycle callbacks. Registering a driver is enough to wire its probe,
/// bring-up and polling into the device model; `drivers::init`/`drivers::poll`
/// never hard-code driver names.
#[derive(Clone, Copy)]
pub struct Driver {
    pub name: &'static str,
    pub rule: MatchRule,
    pub probe: fn(&mut Device) -> Result<()>,
    /// Ordering phase for [`start_thread`](Self::start_thread).
    pub start_phase: u8,
    /// Optional thread-context start callback (interrupts enabled).
    pub start_thread: Option<fn() -> Result<()>>,
    /// Optional thread-context poll callback (input-producing drivers).
    pub poll: Option<fn() -> usize>,
}

static DEVICES: SpinLock<Vec<Device>> = SpinLock::new(Vec::new());
static DRIVERS: SpinLock<Option<Arc<[Driver]>>> = SpinLock::new(None);
/// Page-table root used for BAR mappings (for the mapping sanity check).
static ROOT: SpinLock<u64> = SpinLock::new(0);

// ---------------------------------------------------------------------------
// Driver registry and matching
// ---------------------------------------------------------------------------

/// Register a driver; names must be unique.
pub fn register_driver(driver: Driver) -> Result<()> {
    let mut registry = DRIVERS.lock();
    let list = registry.as_deref().unwrap_or_default();
    if list.iter().any(|d| d.name == driver.name) {
        return Err(Error::conflict("device: driver already registered"));
    }
    let mut next = list.to_vec();
    next.push(driver);
    *registry = Some(next.into());
    Ok(())
}

/// Snapshot of the registered driver table (used by `drivers::init` to run
/// bring-up callbacks by phase without holding the registry lock).
pub fn drivers_snapshot() -> Vec<Driver> {
    DRIVERS.lock().as_deref().unwrap_or_default().to_vec()
}

/// Poll every registered driver that exposes a poll callback, without holding
/// the registry lock across the callbacks. Returns the summed event count.
pub fn poll_drivers() -> usize {
    // Clone only the Arc. Callbacks run without a registry lock, allocation
    // or an arbitrary limit on the number of registered pollers.
    let snapshot = DRIVERS.lock().clone();
    snapshot
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|d| d.poll)
        .map(|poll| poll())
        .sum()
}

/// Pure match test for a rule against a device identity.
pub fn matches(
    rule: MatchRule,
    vendor: u16,
    device: u16,
    class: u8,
    subclass: u8,
    prog_if: u8,
) -> bool {
    match rule {
        MatchRule::VendorDevice(v, d) => vendor == v && device == d,
        MatchRule::Class(c, s) => class == c && subclass == s,
        MatchRule::ClassProgIf(c, s, p) => class == c && subclass == s && prog_if == p,
    }
}

/// Snapshot of the device model for the status screen.
pub fn stats() -> DeviceStats {
    let devs = DEVICES.lock();
    let mut mmio_regions = 0usize;
    let mut io_regions = 0usize;
    let mut bound = 0usize;
    for d in devs.iter() {
        mmio_regions += d.mmio.len();
        io_regions += d.io.len();
        if d.state == DeviceState::Bound {
            bound += 1;
        }
    }
    DeviceStats {
        total: devs.len(),
        bound,
        mmio_regions,
        io_regions,
        vectors_in_use: interrupts::vectors_in_use(),
    }
}

/// Try to bind `dev` to the first driver whose rule matches.
///
/// Returns `Ok(None)` when nothing matched, `Ok(Some(name))` on a successful
/// probe and `Err(probe_error)` when the probe failed (state becomes `Failed`).
fn bind_device(dev: &mut Device, drivers: &[Driver]) -> Result<Option<&'static str>> {
    for drv in drivers {
        if matches(
            drv.rule,
            dev.vendor,
            dev.device,
            dev.class,
            dev.subclass,
            dev.prog_if,
        ) {
            dev.driver = Some(drv.name);
            match (drv.probe)(dev) {
                Ok(()) => {
                    dev.state = DeviceState::Bound;
                    return Ok(Some(drv.name));
                }
                Err(e) => {
                    dev.state = DeviceState::Failed;
                    return Err(e);
                }
            }
        }
    }
    Ok(None)
}

/// Human-readable name for a PCI class/subclass pair.
pub fn class_name(class: u8, subclass: u8) -> &'static str {
    match class {
        0x00 => "unclassified",
        0x01 => match subclass {
            0x01 => "ide",
            0x05 => "ata",
            0x06 => "ahci",
            0x08 => "nvme",
            _ => "storage",
        },
        0x02 => "network",
        0x03 => match subclass {
            0x00 => "vga",
            _ => "display",
        },
        0x04 => "multimedia",
        0x05 => "memory",
        0x06 => match subclass {
            0x00 => "host-bridge",
            0x01 => "isa-bridge",
            0x04 => "pci-bridge",
            _ => "bridge",
        },
        0x07 => "communication",
        0x0C => match subclass {
            0x03 => "usb",
            _ => "serial-bus",
        },
        _ => "device",
    }
}

// ---------------------------------------------------------------------------
// Resource distribution
// ---------------------------------------------------------------------------

/// Map one MMIO BAR into the vmem MMIO window (UC, RW, NX).
fn map_bar(root: u64, phys: u64, len: u64) -> Result<u64> {
    match heap::with_phys(|p| {
        vmem::map_mmio(p, root, phys, len, MapFlags::new(MemType::Uc).write(true))
    }) {
        Some(Ok(va)) => Ok(va),
        Some(Err(e)) => Err(e),
        None => Err(Error::missing("device: physical allocator unavailable")),
    }
}

/// Build the device table from the enumerated PCI functions, map every MMIO
/// BAR and record I/O port ranges, then bind registered drivers.
///
/// Takes ownership of the `Vec<PciDevice>` produced by `pci::init`: the
/// device table is the single persistent owner of device state. Must run after
/// `pci::init` (and `heap::init`); runs with IF=0.
pub fn init(root: u64, pci_devs: Vec<PciDevice>) -> Result<()> {
    *ROOT.lock() = root;

    let mut out: Vec<Device> = Vec::new();
    let mut mmio_regions = 0usize;
    let mut io_regions = 0usize;

    for pd in pci_devs.iter() {
        let mut dev = Device {
            pci: pd.addr,
            vendor: pd.vendor,
            device: pd.device,
            class: pd.class,
            subclass: pd.subclass,
            prog_if: pd.prog_if,
            name: class_name(pd.class, pd.subclass),
            driver: None,
            mmio: Vec::new(),
            io: Vec::new(),
            #[cfg(feature = "selftest")]
            vector: None,
            state: DeviceState::Unbound,
            driver_data: None,
        };

        let kind = pd.header_type & 0x7F;
        if kind == 0 || kind == 1 {
            let mut i = 0usize;
            while i < 6 {
                let off = 0x10 + (i as u8) * 4;
                let raw = pci::read32(pd.addr, off);
                let size = pd.bar_sizes[i];
                let base = pd.bars[i];
                if raw & 1 != 0 {
                    // I/O BAR: base is a port number, must fit in 64 KiB.
                    if size != 0 && base != 0 && base + size <= 0x1_0000 {
                        dev.io.push(IoRegion {
                            bar: i as u8,
                            base: base as u16,
                            len: size as u16,
                        });
                        io_regions += 1;
                    }
                    i += 1;
                    continue;
                }
                let typ = (raw >> 1) & 0x3;
                if typ == 2 {
                    // 64-bit MMIO BAR: the high half (slot i+1) is not a BAR.
                    if size != 0 && base != 0 {
                        let va = map_bar(root, base, size)?;
                        dev.mmio.push(MmioRegion {
                            bar: i as u8,
                            phys: base,
                            va,
                            len: size,
                        });
                        mmio_regions += 1;
                    }
                    i += 2;
                    continue;
                }
                if typ == 0 && size != 0 && base != 0 {
                    let va = map_bar(root, base, size)?;
                    dev.mmio.push(MmioRegion {
                        bar: i as u8,
                        phys: base,
                        va,
                        len: size,
                    });
                    mmio_regions += 1;
                }
                i += 1;
            }
        }
        out.push(dev);
    }

    // Bind drivers outside the registry lock so probes may allocate vectors,
    // register interrupt handlers or touch the device table.
    let drivers = drivers_snapshot();
    let mut bound = 0usize;
    for dev in out.iter_mut() {
        match bind_device(dev, &drivers) {
            Ok(Some(_)) => bound += 1,
            Ok(None) => {}
            Err(e) => {
                kprintln!(
                    "[kernel] device: driver {} probe failed on {:02x}:{:02x}.{} {:04x}:{:04x}: {}",
                    dev.driver.unwrap_or("?"),
                    dev.pci.bus,
                    dev.pci.dev,
                    dev.pci.func,
                    dev.vendor,
                    dev.device,
                    e
                );
            }
        }
    }

    let total = out.len();
    for d in out.iter() {
        kprintln!(
            "[kernel] device: {:02x}:{:02x}.{} {:04x}:{:04x} {} -> {} (mmio {}, io {})",
            d.pci.bus,
            d.pci.dev,
            d.pci.func,
            d.vendor,
            d.device,
            d.name,
            d.driver.unwrap_or("unbound"),
            d.mmio.len(),
            d.io.len()
        );
    }
    *DEVICES.lock() = out;
    kprintln!(
        "[kernel] device: model ready, {} device(s), {} MMIO region(s), {} IO region(s), {} bound, {} driver(s)",
        total,
        mmio_regions,
        io_regions,
        bound,
        drivers.len()
    );
    Ok(())
}

/// Run `f` with the device table (interrupts disabled inside).
pub fn with_devices<R>(f: impl FnOnce(&[Device]) -> R) -> R {
    let devs = DEVICES.lock();
    f(&devs)
}

/// Run `f` on the driver-private state of device `index`. The closure must
/// not block or do I/O (the device table lock is held); clone an `Arc` out of
/// the state and operate on it after the closure returns when needed.
pub fn with_driver_data<T: 'static, R>(index: usize, f: impl FnOnce(&T) -> R) -> Option<R> {
    let devs = DEVICES.lock();
    devs.get(index)?.driver_data::<T>().map(f)
}

/// Mutable variant of [`with_driver_data`] (same locking contract).
pub fn with_driver_data_mut<T: 'static, R>(index: usize, f: impl FnOnce(&mut T) -> R) -> Option<R> {
    let mut devs = DEVICES.lock();
    devs.get_mut(index)?.driver_data_mut::<T>().map(f)
}

// ---------------------------------------------------------------------------
// Timeout / polling helpers
// ---------------------------------------------------------------------------

/// Fixed slots for threads blocked in `wait_until` (single-core kernel; a
/// handful of concurrent I/O waiters at most). Overflow falls back to 1 ms
/// timer polling.
const MAX_IO_WAITERS: usize = 4;
static IO_WAITERS: [AtomicU64; MAX_IO_WAITERS] = [const { AtomicU64::new(0) }; MAX_IO_WAITERS];
/// Bumped by `notify_io` on every device interrupt so a waiter that is about
/// to block can detect an event that arrived between its poll and the block.
static IO_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Wake every thread currently blocked in [`wait_until`]. Safe from IRQ
/// context (no allocation, only atomic swaps and `thread::wake`).
pub fn notify_io() {
    IO_GENERATION.fetch_add(1, Ordering::Release);
    for slot in IO_WAITERS.iter() {
        let tid = slot.swap(0, Ordering::AcqRel);
        if tid != 0 {
            thread::wake(tid);
        }
    }
}

fn register_io_waiter(tid: u64) -> bool {
    for slot in IO_WAITERS.iter() {
        if slot
            .compare_exchange(0, tid, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return true;
        }
    }
    false
}

fn unregister_io_waiter(tid: u64) {
    for slot in IO_WAITERS.iter() {
        // Atomic CAS: the slot is ours or already cleared by notify_io.
        let _ = slot.compare_exchange(tid, 0, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// Program MSI delivery for `handler` and log+free the vector on failure.
fn msi_setup(
    addr: PciAddr,
    handler: fn(),
    program: impl FnOnce(u8, u8) -> Result<()>,
) -> Option<u8> {
    let dest = crate::arch::apic::lapic_id();
    let vector = interrupts::alloc_vector_with_handler(handler).ok()?;
    match program(dest, vector) {
        Ok(()) => Some(vector),
        Err(e) => {
            kprintln!(
                "[device] MSI setup failed on {:02x}:{:02x}.{}: {}",
                addr.bus,
                addr.dev,
                addr.func,
                e
            );
            crate::error::best_effort(interrupts::free_vector_with_handler(vector));
            None
        }
    }
}

/// Switch a PCI function to MSI delivery on the APIC backend, wiring
/// `handler` to a freshly allocated vector from the device pool.
///
/// Returns `Some(vector)` when MSI is active. Returns `None` when the caller
/// must keep polling: legacy PIC backend (no LAPIC to deliver MSI), no MSI
/// capability, vector pool exhausted, or programming failure.
///
/// The handler runs with IF=0; it must acknowledge the device (if the device
/// needs an explicit ack) and call [`notify_io`] so threads blocked in
/// [`wait_until`] wake on the completion instead of the next 1 ms tick.
pub fn try_enable_msi(addr: PciAddr, handler: fn()) -> Option<u8> {
    if interrupts::backend() != interrupts::Backend::Apic {
        return None;
    }
    pci::cap_offset(addr, pci::CAP_MSI)?;
    msi_setup(addr, handler, |dest, vector| {
        pci::enable_msi(addr, dest, vector)
    })
}

/// Switch a PCI function to MSI-X delivery through table entry 0 (the table
/// is mapped at `table_va` by the caller from the device's MMIO BARs). Same
/// contract and fallback as [`try_enable_msi`].
pub fn try_enable_msix(addr: PciAddr, table_va: u64, handler: fn()) -> Option<u8> {
    if interrupts::backend() != interrupts::Backend::Apic {
        return None;
    }
    pci::msix_info(addr)?;
    msi_setup(addr, handler, |dest, vector| {
        pci::enable_msix(addr, table_va, 0, dest, vector)
    })
}

/// Wait until `cond` becomes true or `timeout_us` elapses.
///
/// Polls `cond` and then blocks on the scheduler until either the deadline
/// arrives or a driver calls [`notify_io`] from its interrupt handler (xHCI,
/// AHCI and NVMe ISRs do), so interrupt-driven completions wake the waiter
/// without waiting for the next 1 ms tick. Drivers without an interrupt path
/// (legacy PIC backend, no MSI) still make progress through the deadline /
/// wakeup path. Must be called from a thread context with interrupts enabled.
pub fn wait_until(timeout_us: u64, mut cond: impl FnMut() -> bool) -> bool {
    let deadline_us = time::uptime_us().saturating_add(timeout_us);
    let deadline_tick = time::ticks().saturating_add(timeout_us.div_ceil(1000));
    let tid = thread::current_tid();
    loop {
        // Snapshot the generation *before* polling `cond`: an interrupt that
        // fires while cond() runs bumps it, and the check under IF=0 below
        // then makes us re-poll instead of sleeping through the event.
        let generation = IO_GENERATION.load(Ordering::Acquire);
        if cond() {
            return true;
        }
        if time::uptime_us() >= deadline_us {
            return false;
        }
        let was = cpu::irq_save();
        if !register_io_waiter(tid) {
            cpu::irq_restore(was);
            thread::sleep_ms(1);
            continue;
        }
        let current = IO_GENERATION.load(Ordering::Acquire);
        if current != generation {
            // An event arrived before we blocked; re-poll immediately.
            unregister_io_waiter(tid);
            cpu::irq_restore(was);
            continue;
        }
        // Block with IF=0 held; `block_until_or_wake` returns with IF=0 and
        // notify_io() from the ISR wakes us. Cap the block at one tick so
        // conditions that advance on timer ticks (or are changed by another
        // thread without notify_io) are still polled every millisecond, as
        // the original polling loop did.
        let wake_tick = deadline_tick.min(time::ticks().saturating_add(1));
        let _signaled = thread::block_until_or_wake(wake_tick);
        unregister_io_waiter(tid);
        cpu::irq_restore(was);
    }
}

/// Wait until `cond` becomes true or `timeout_ms` elapses (see `wait_until`).
#[cfg(feature = "selftest")]
pub fn poll_until(timeout_ms: u64, cond: impl FnMut() -> bool) -> bool {
    wait_until(timeout_ms.saturating_mul(1000), cond)
}

// ---------------------------------------------------------------------------
// Self-test
// ---------------------------------------------------------------------------

#[cfg(feature = "selftest")]
mod selftests {
    use super::*;
    use core::sync::atomic::{AtomicU32, Ordering};

    static PROBE_CALLS: AtomicU32 = AtomicU32::new(0);

    fn selftest_probe_ok(dev: &mut Device) -> Result<()> {
        PROBE_CALLS.fetch_add(1, Ordering::Relaxed);
        dev.vector = Some(interrupts::VECTOR_BASE);
        Ok(())
    }

    fn selftest_probe_fail(_dev: &mut Device) -> Result<()> {
        Err(Error::hardware("probe failed on purpose"))
    }

    fn fake_device(vendor: u16, device: u16, class: u8, subclass: u8) -> Device {
        Device {
            pci: PciAddr::new(0, 0, 0),
            vendor,
            device,
            class,
            subclass,
            prog_if: 0,
            name: class_name(class, subclass),
            driver: None,
            mmio: Vec::new(),
            io: Vec::new(),
            vector: None,
            state: DeviceState::Unbound,
            driver_data: None,
        }
    }

    /// Self-test: match rules, probe binding, timeout helpers, the vector
    /// registry contract (via `interrupts`) and the sanity of distributed BAR
    /// resources. Only compiled when the `selftest` feature is enabled.
    pub fn selftest() -> Result<()> {
        let base_in_use = interrupts::vectors_in_use();

        // ---- 1. match rules and probe binding ---------------------------------
        if !matches(
            MatchRule::VendorDevice(0x1AF4, 0x1001),
            0x1AF4,
            0x1001,
            0x01,
            0x00,
            0x00,
        ) {
            return Err(Error::corrupt("device selftest: exact match missed"));
        }
        if matches(
            MatchRule::VendorDevice(0x1AF4, 0x1001),
            0x1AF4,
            0x1002,
            0x01,
            0x00,
            0x00,
        ) {
            return Err(Error::corrupt(
                "device selftest: exact match accepted wrong device",
            ));
        }
        if matches(
            MatchRule::VendorDevice(0x1AF4, 0x1001),
            0x8086,
            0x1001,
            0x01,
            0x00,
            0x00,
        ) {
            return Err(Error::corrupt(
                "device selftest: exact match accepted wrong vendor",
            ));
        }
        if !matches(
            MatchRule::Class(0x01, 0x06),
            0x8086,
            0x2922,
            0x01,
            0x06,
            0x01,
        ) {
            return Err(Error::corrupt("device selftest: class wildcard missed"));
        }
        if matches(
            MatchRule::Class(0x01, 0x06),
            0x8086,
            0x2922,
            0x01,
            0x05,
            0x01,
        ) {
            return Err(Error::corrupt(
                "device selftest: class wildcard accepted wrong subclass",
            ));
        }
        if !matches(
            MatchRule::ClassProgIf(0x0C, 0x03, 0x30),
            0x1B36,
            0x000D,
            0x0C,
            0x03,
            0x30,
        ) {
            return Err(Error::corrupt("device selftest: class+prog_if rule missed"));
        }
        if matches(
            MatchRule::ClassProgIf(0x0C, 0x03, 0x30),
            0x8086,
            0x293A,
            0x0C,
            0x03,
            0x20,
        ) {
            return Err(Error::corrupt(
                "device selftest: class+prog_if rule accepted wrong prog_if",
            ));
        }

        let drivers = [
            Driver {
                name: "virtio-test",
                rule: MatchRule::VendorDevice(0x1AF4, 0x1001),
                probe: selftest_probe_ok,
                start_phase: START_PHASE_NONE,
                start_thread: None,
                poll: None,
            },
            Driver {
                name: "storage-test",
                rule: MatchRule::Class(0x01, 0x06),
                probe: selftest_probe_fail,
                start_phase: START_PHASE_NONE,
                start_thread: None,
                poll: None,
            },
        ];

        let mut a = fake_device(0x1AF4, 0x1001, 0x01, 0x00);
        let mut b = fake_device(0x1234, 0x5678, 0x02, 0x00);
        let mut c = fake_device(0x8086, 0x2922, 0x01, 0x06);
        let before = PROBE_CALLS.load(Ordering::Relaxed);

        match bind_device(&mut a, &drivers)? {
            Some("virtio-test") => {}
            _ => return Err(Error::corrupt("device selftest: exact driver did not bind")),
        }
        if a.state != DeviceState::Bound || a.driver != Some("virtio-test") {
            return Err(Error::corrupt("device selftest: bound state wrong"));
        }
        if a.vector != Some(interrupts::VECTOR_BASE) {
            return Err(Error::corrupt(
                "device selftest: probe did not run on device",
            ));
        }
        if bind_device(&mut b, &drivers)?.is_some() || b.state != DeviceState::Unbound {
            return Err(Error::corrupt("device selftest: unknown device got bound"));
        }
        if bind_device(&mut c, &drivers).is_ok() || c.state != DeviceState::Failed {
            return Err(Error::corrupt(
                "device selftest: failing probe not reported",
            ));
        }
        if c.driver != Some("storage-test") {
            return Err(Error::corrupt(
                "device selftest: class driver not recorded on failure",
            ));
        }
        if PROBE_CALLS.load(Ordering::Relaxed) != before + 1 {
            return Err(Error::corrupt(
                "device selftest: probe ran unexpected number of times",
            ));
        }

        // ---- 3. timeout helpers ----------------------------------------------
        if !wait_until(10_000, || true) {
            return Err(Error::corrupt(
                "device selftest: wait_until immediate condition failed",
            ));
        }
        if wait_until(0, || false) {
            return Err(Error::timeout(
                "device selftest: wait_until zero timeout succeeded",
            ));
        }
        if poll_until(0, || false) {
            return Err(Error::timeout(
                "device selftest: poll_until zero timeout succeeded",
            ));
        }
        let mut calls = 0u32;
        if !poll_until(100, || {
            calls += 1;
            calls >= 3
        }) {
            return Err(Error::corrupt(
                "device selftest: poll_until never saw the condition",
            ));
        }
        if calls < 3 {
            return Err(Error::corrupt(
                "device selftest: poll_until condition calls wrong",
            ));
        }
        let before_us = time::uptime_us();
        if poll_until(4, || false) {
            return Err(Error::timeout(
                "device selftest: poll_until timeout returned true",
            ));
        }
        if time::uptime_us().saturating_sub(before_us) < 3_000 {
            return Err(Error::timeout(
                "device selftest: poll_until returned before timeout",
            ));
        }

        // ---- 3. distributed resources are mapped as expected -----------------
        let root = *ROOT.lock();
        let devs = DEVICES.lock();
        let mut total_res = 0usize;
        for d in devs.iter() {
            for m in d.mmio.iter() {
                total_res += 1;
                if m.len == 0 || !m.len.is_power_of_two() {
                    return Err(Error::corrupt(
                        "device selftest: MMIO region length not power of two",
                    ));
                }
                if m.va == 0 {
                    return Err(Error::missing("device selftest: MMIO region has no VA"));
                }
                let Some(q) = vmem::query(root, m.va) else {
                    return Err(Error::missing("device selftest: MMIO region not mapped"));
                };
                if q.paddr != (m.phys & !0xFFF) {
                    return Err(Error::corrupt(
                        "device selftest: MMIO mapping points at wrong phys",
                    ));
                }
                if q.mem != Some(MemType::Uc) || !q.write || q.exec || q.user {
                    return Err(Error::corrupt(
                        "device selftest: MMIO mapping flags wrong (want UC RW NX)",
                    ));
                }
            }
            for io in d.io.iter() {
                total_res += 1;
                if io.bar >= 6 {
                    return Err(Error::corrupt(
                        "device selftest: IO region has bad BAR index",
                    ));
                }
                if io.len == 0 || !io.len.is_power_of_two() {
                    return Err(Error::corrupt(
                        "device selftest: IO region length not power of two",
                    ));
                }
                if (io.base as u64) + (io.len as u64) > 0x1_0000 {
                    return Err(Error::corrupt(
                        "device selftest: IO region outside 64K port space",
                    ));
                }
            }
        }
        if total_res == 0 {
            return Err(Error::corrupt(
                "device selftest: no BAR resources distributed",
            ));
        }
        if interrupts::vectors_in_use() != base_in_use {
            return Err(Error::corrupt(
                "device selftest: vector usage changed during selftest",
            ));
        }
        let mut total = 0usize;
        let mut mmio = 0usize;
        let mut io = 0usize;
        let mut bound = 0usize;
        for d in devs.iter() {
            total += 1;
            mmio += d.mmio.len();
            io += d.io.len();
            if d.state == DeviceState::Bound {
                bound += 1;
            }
        }
        drop(devs);

        kprintln!(
            "[kernel] device: model ok (match rules, probe binding, timeout helper, resources)"
        );
        crate::report!("device.total", "{}", total);
        crate::report!("device.mmio", "{}", mmio);
        crate::report!("device.io", "{}", io);
        crate::report!("device.bound", "{}", bound);
        crate::report!("device.selftest", "ok");
        Ok(())
    }
}

#[cfg(feature = "selftest")]
pub use selftests::selftest;
