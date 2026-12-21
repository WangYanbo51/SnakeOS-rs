//! Device model, driver matching and resource distribution (stage 4b).
//!
//! Sits on top of the PCI enumeration in `pci.rs` and turns every enumerated
//! function into a `Device` that carries its distributed resources:
//! - MMIO BARs are mapped into the vmem MMIO window as UC / RW / NX,
//! - I/O BARs are recorded as port ranges (x86 port I/O needs no mapping),
//! - MSI vectors come from a 16-entry pool (48..=63) shared with `interrupts`.
//!
//! Drivers register a `MatchRule` (`vendor:device` exact or `class:subclass`)
//! plus a `probe` callback. `init()` walks every device once and binds the
//! first matching driver; a failing probe leaves the device in `Failed` state
//! without disturbing the remaining devices.

use alloc::vec::Vec;

use crate::acpi::AcpiInfo;
use crate::heap;
use crate::interrupts;
use crate::kprintln;
use crate::pci::{self, PciAddr, PciDevice};
use crate::sync::SpinLock;
use crate::time;
use crate::vmem::{self, MapFlags, MemType};

/// One mapped MMIO BAR window.
#[derive(Clone, Copy)]
pub struct MmioRegion {
    /// BAR index (0..5) inside the function's configuration header.
    pub bar: u8,
    /// Physical base programmed into the BAR.
    pub phys: u64,
    /// Virtual address returned by `vmem::map_mmio` (UC, RW, NX).
    pub va: u64,
    /// Window size in bytes (power of two).
    pub len: u64,
}

/// One I/O BAR port range.
#[derive(Clone, Copy)]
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
    #[allow(dead_code)]
    pub prog_if: u8,
    /// Human-readable class name (e.g. "ahci", "display", "host-bridge").
    pub name: &'static str,
    /// Name of the bound driver, if any.
    pub driver: Option<&'static str>,
    pub mmio: Vec<MmioRegion>,
    pub io: Vec<IoRegion>,
    pub vector: Option<u8>,
    pub state: DeviceState,
}

impl Device {
    #[allow(dead_code)]
    pub fn has_mmio(&self) -> bool {
        !self.mmio.is_empty()
    }

    #[allow(dead_code)]
    pub fn has_io(&self) -> bool {
        !self.io.is_empty()
    }

    /// Virtual address of the mapping for BAR `bar`, if it was distributed.
    #[allow(dead_code)]
    pub fn find_mmio(&self, bar: u8) -> Option<&MmioRegion> {
        self.mmio.iter().find(|m| m.bar == bar)
    }
}

/// How a driver selects the devices it can drive.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MatchRule {
    /// Exact `vendor:device` pair (e.g. QEMU pci-testdev 1b36:0005).
    VendorDevice(u16, u16),
    /// `class:subclass` wildcard: matches any vendor/device of that class.
    Class(u8, u8),
}

/// A registered driver: match rule + probe callback.
#[derive(Clone, Copy)]
pub struct Driver {
    pub name: &'static str,
    pub rule: MatchRule,
    pub probe: fn(&mut Device) -> Result<(), &'static str>,
}

/// Statistics snapshot for the status screen / logs.
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct DeviceStats {
    pub total: usize,
    pub bound: usize,
    pub mmio_regions: usize,
    pub io_regions: usize,
    pub vectors_in_use: u32,
}

static DEVICES: SpinLock<Vec<Device>> = SpinLock::new(Vec::new());
static DRIVERS: SpinLock<Vec<Driver>> = SpinLock::new(Vec::new());
/// Bit `i` set = vector `VECTOR_BASE + i` is allocated.
static VECTOR_BITS: SpinLock<u16> = SpinLock::new(0);
/// Page-table root used for BAR mappings (for the mapping sanity check).
static ROOT: SpinLock<u64> = SpinLock::new(0);

// ---------------------------------------------------------------------------
// Vector pool (48..=63)
// ---------------------------------------------------------------------------

/// Allocate one MSI vector from the pool 48..=63.
pub fn alloc_vector() -> Result<u8, &'static str> {
    let mut bits = VECTOR_BITS.lock();
    for i in 0..interrupts::VECTOR_COUNT {
        let mask = 1u16 << i;
        if *bits & mask == 0 {
            *bits |= mask;
            return Ok(interrupts::VECTOR_BASE + i);
        }
    }
    Err("device: vector pool exhausted (48..63 all in use)")
}

/// Return a vector to the pool.
pub fn free_vector(vector: u8) -> Result<(), &'static str> {
    if vector < interrupts::VECTOR_BASE
        || vector >= interrupts::VECTOR_BASE + interrupts::VECTOR_COUNT
    {
        return Err("device: vector outside pool 48..63");
    }
    let mut bits = VECTOR_BITS.lock();
    let mask = 1u16 << (vector - interrupts::VECTOR_BASE);
    if *bits & mask == 0 {
        return Err("device: vector was not allocated");
    }
    *bits &= !mask;
    Ok(())
}

pub fn vectors_in_use() -> u32 {
    VECTOR_BITS.lock().count_ones()
}

// ---------------------------------------------------------------------------
// Driver registry and matching
// ---------------------------------------------------------------------------

/// Register a driver; names must be unique.
#[allow(dead_code)]
pub fn register_driver(driver: Driver) -> Result<(), &'static str> {
    let mut list = DRIVERS.lock();
    if list.iter().any(|d| d.name == driver.name) {
        return Err("device: driver already registered");
    }
    list.push(driver);
    Ok(())
}

/// Pure match test for a rule against a device identity.
pub fn matches(rule: MatchRule, vendor: u16, device: u16, class: u8, subclass: u8) -> bool {
    match rule {
        MatchRule::VendorDevice(v, d) => vendor == v && device == d,
        MatchRule::Class(c, s) => class == c && subclass == s,
    }
}

/// Try to bind `dev` to the first driver whose rule matches.
///
/// Returns `Ok(None)` when nothing matched, `Ok(Some(name))` on a successful
/// probe and `Err(probe_error)` when the probe failed (state becomes `Failed`).
fn bind_device(dev: &mut Device, drivers: &[Driver]) -> Result<Option<&'static str>, &'static str> {
    for drv in drivers {
        if matches(drv.rule, dev.vendor, dev.device, dev.class, dev.subclass) {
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
fn map_bar(root: u64, phys: u64, len: u64) -> Result<u64, &'static str> {
    match heap::with_phys(|p| {
        vmem::map_mmio(
            p,
            root,
            phys,
            len,
            MapFlags::new(MemType::Uc).write(true),
        )
    }) {
        Some(Ok(va)) => Ok(va),
        Some(Err(e)) => Err(e),
        None => Err("device: physical allocator unavailable"),
    }
}

/// Build the device table from the enumerated PCI functions, map every MMIO
/// BAR and record I/O port ranges, then bind registered drivers.
///
/// Must run after `pci::init` (and `heap::init`); runs with IF=0.
pub fn init(root: u64, _acpi: &AcpiInfo) -> Result<(), &'static str> {
    *ROOT.lock() = root;
    let pci_devs: Vec<PciDevice> = pci::with_devices(|d| d.to_vec());

    let mut out: Vec<Device> = Vec::new();
    let mut mmio_regions = 0usize;
    let mut io_regions = 0usize;

    for pd in &pci_devs {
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
            vector: None,
            state: DeviceState::Unbound,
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
    let drivers: Vec<Driver> = DRIVERS.lock().clone();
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
#[allow(dead_code)]
pub fn with_devices<R>(f: impl FnOnce(&[Device]) -> R) -> R {
    let devs = DEVICES.lock();
    f(&devs)
}

#[allow(dead_code)]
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
        vectors_in_use: vectors_in_use(),
    }
}

// ---------------------------------------------------------------------------
// Timeout / polling helpers
// ---------------------------------------------------------------------------

/// Wait until `cond` becomes true or `timeout_us` elapses.
///
/// Polls once per millisecond by sleeping on the scheduler's sleep list, so
/// other threads run meanwhile. Must be called from a thread context with
/// interrupts enabled.
pub fn wait_until(timeout_us: u64, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = time::uptime_us().saturating_add(timeout_us);
    loop {
        if cond() {
            return true;
        }
        if time::uptime_us() >= deadline {
            return false;
        }
        time::sleep_ms(1);
    }
}

/// Wait until `cond` becomes true or `timeout_ms` elapses (see `wait_until`).
pub fn poll_until(timeout_ms: u64, cond: impl FnMut() -> bool) -> bool {
    wait_until(timeout_ms.saturating_mul(1000), cond)
}

// ---------------------------------------------------------------------------
// Self-test
// ---------------------------------------------------------------------------

use core::sync::atomic::{AtomicU32, Ordering};

static PROBE_CALLS: AtomicU32 = AtomicU32::new(0);

fn selftest_probe_ok(dev: &mut Device) -> Result<(), &'static str> {
    PROBE_CALLS.fetch_add(1, Ordering::Relaxed);
    dev.vector = Some(interrupts::VECTOR_BASE);
    Ok(())
}

fn selftest_probe_fail(_dev: &mut Device) -> Result<(), &'static str> {
    Err("probe failed on purpose")
}

fn selftest_handler() {}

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
    }
}

/// Self-test: vector pool, match rules, probe binding, timeout helpers,
/// interrupt-vector registry and the sanity of distributed BAR resources.
pub fn selftest() -> Result<(), &'static str> {
    let base_in_use = vectors_in_use();

    // ---- 1. vector pool: alloc all 16, reject the 17th, free and reuse -----
    let mut got = [0u8; interrupts::VECTOR_COUNT as usize];
    for slot in got.iter_mut() {
        *slot = alloc_vector()?;
    }
    if got[0] != interrupts::VECTOR_BASE {
        return Err("device selftest: vector pool base is not 48");
    }
    for i in 1..got.len() {
        if got[i] != got[i - 1] + 1 {
            return Err("device selftest: vector pool not sequential");
        }
    }
    if got[got.len() - 1] != interrupts::VECTOR_BASE + interrupts::VECTOR_COUNT - 1 {
        return Err("device selftest: vector pool top is not 63");
    }
    if alloc_vector().is_ok() {
        return Err("device selftest: exhausted pool still allocated");
    }
    if free_vector(interrupts::VECTOR_BASE - 1).is_ok()
        || free_vector(interrupts::VECTOR_BASE + interrupts::VECTOR_COUNT).is_ok()
    {
        return Err("device selftest: out-of-range vector freed");
    }
    for v in got.iter() {
        free_vector(*v)?;
    }
    if free_vector(got[0]).is_ok() {
        return Err("device selftest: double free accepted");
    }
    if vectors_in_use() != base_in_use {
        return Err("device selftest: vector pool leak");
    }
    let reused = alloc_vector()?;
    if reused != interrupts::VECTOR_BASE {
        return Err("device selftest: pool did not wrap back to 48");
    }
    free_vector(reused)?;

    // ---- 2. match rules and probe binding ---------------------------------
    if !matches(MatchRule::VendorDevice(0x1AF4, 0x1001), 0x1AF4, 0x1001, 0x01, 0x00) {
        return Err("device selftest: exact match missed");
    }
    if matches(MatchRule::VendorDevice(0x1AF4, 0x1001), 0x1AF4, 0x1002, 0x01, 0x00) {
        return Err("device selftest: exact match accepted wrong device");
    }
    if matches(MatchRule::VendorDevice(0x1AF4, 0x1001), 0x8086, 0x1001, 0x01, 0x00) {
        return Err("device selftest: exact match accepted wrong vendor");
    }
    if !matches(MatchRule::Class(0x01, 0x06), 0x8086, 0x2922, 0x01, 0x06) {
        return Err("device selftest: class wildcard missed");
    }
    if matches(MatchRule::Class(0x01, 0x06), 0x8086, 0x2922, 0x01, 0x05) {
        return Err("device selftest: class wildcard accepted wrong subclass");
    }

    let drivers = [
        Driver {
            name: "virtio-test",
            rule: MatchRule::VendorDevice(0x1AF4, 0x1001),
            probe: selftest_probe_ok,
        },
        Driver {
            name: "storage-test",
            rule: MatchRule::Class(0x01, 0x06),
            probe: selftest_probe_fail,
        },
    ];

    let mut a = fake_device(0x1AF4, 0x1001, 0x01, 0x00);
    let mut b = fake_device(0x1234, 0x5678, 0x02, 0x00);
    let mut c = fake_device(0x8086, 0x2922, 0x01, 0x06);
    let before = PROBE_CALLS.load(Ordering::Relaxed);

    match bind_device(&mut a, &drivers)? {
        Some("virtio-test") => {}
        _ => return Err("device selftest: exact driver did not bind"),
    }
    if a.state != DeviceState::Bound || a.driver != Some("virtio-test") {
        return Err("device selftest: bound state wrong");
    }
    if a.vector != Some(interrupts::VECTOR_BASE) {
        return Err("device selftest: probe did not run on device");
    }
    if bind_device(&mut b, &drivers)?.is_some() || b.state != DeviceState::Unbound {
        return Err("device selftest: unknown device got bound");
    }
    if bind_device(&mut c, &drivers).is_ok() || c.state != DeviceState::Failed {
        return Err("device selftest: failing probe not reported");
    }
    if c.driver != Some("storage-test") {
        return Err("device selftest: class driver not recorded on failure");
    }
    if PROBE_CALLS.load(Ordering::Relaxed) != before + 1 {
        return Err("device selftest: probe ran unexpected number of times");
    }

    // ---- 3. timeout helpers ----------------------------------------------
    if !wait_until(10_000, || true) {
        return Err("device selftest: wait_until immediate condition failed");
    }
    if wait_until(0, || false) {
        return Err("device selftest: wait_until zero timeout succeeded");
    }
    if poll_until(0, || false) {
        return Err("device selftest: poll_until zero timeout succeeded");
    }
    let mut calls = 0u32;
    if !poll_until(100, || {
        calls += 1;
        calls >= 3
    }) {
        return Err("device selftest: poll_until never saw the condition");
    }
    if calls < 3 {
        return Err("device selftest: poll_until condition calls wrong");
    }
    let before_us = time::uptime_us();
    if poll_until(4, || false) {
        return Err("device selftest: poll_until timeout returned true");
    }
    if time::uptime_us().saturating_sub(before_us) < 3_000 {
        return Err("device selftest: poll_until returned before timeout");
    }

    // ---- 4. interrupt vector registry ------------------------------------
    let mut free_vec = None;
    for v in interrupts::VECTOR_BASE..interrupts::VECTOR_BASE + interrupts::VECTOR_COUNT {
        if !interrupts::vector_registered(v) {
            free_vec = Some(v);
            break;
        }
    }
    let Some(v) = free_vec else {
        return Err("irq selftest: no free vector in 48..63");
    };
    if interrupts::register_vector(interrupts::VECTOR_BASE - 1, selftest_handler).is_ok()
        || interrupts::register_vector(
            interrupts::VECTOR_BASE + interrupts::VECTOR_COUNT,
            selftest_handler,
        )
        .is_ok()
    {
        return Err("irq selftest: out-of-range vector accepted");
    }
    interrupts::register_vector(v, selftest_handler)?;
    if !interrupts::vector_registered(v) {
        return Err("irq selftest: registered vector not reported");
    }
    if interrupts::register_vector(v, selftest_handler).is_ok() {
        return Err("irq selftest: duplicate registration accepted");
    }
    if !interrupts::unregister_vector(v) {
        return Err("irq selftest: unregister failed");
    }
    if interrupts::vector_registered(v) || interrupts::unregister_vector(v) {
        return Err("irq selftest: vector still registered after unregister");
    }
    kprintln!("[kernel] irq: vector registry ok (48..63 register/unregister, duplicate and out-of-range rejected)");

    // ---- 5. distributed resources are mapped as expected -----------------
    let root = *ROOT.lock();
    let devs = DEVICES.lock();
    let mut total_res = 0usize;
    for d in devs.iter() {
        for m in d.mmio.iter() {
            total_res += 1;
            if m.len == 0 || !m.len.is_power_of_two() {
                return Err("device selftest: MMIO region length not power of two");
            }
            if m.va == 0 {
                return Err("device selftest: MMIO region has no VA");
            }
            let Some(q) = vmem::query(root, m.va) else {
                return Err("device selftest: MMIO region not mapped");
            };
            if q.paddr != (m.phys & !0xFFF) {
                return Err("device selftest: MMIO mapping points at wrong phys");
            }
            if q.mem != Some(MemType::Uc) || !q.write || q.exec || q.user {
                return Err("device selftest: MMIO mapping flags wrong (want UC RW NX)");
            }
        }
        for io in d.io.iter() {
            total_res += 1;
            if io.bar >= 6 {
                return Err("device selftest: IO region has bad BAR index");
            }
            if io.len == 0 || !io.len.is_power_of_two() {
                return Err("device selftest: IO region length not power of two");
            }
            if (io.base as u64) + (io.len as u64) > 0x1_0000 {
                return Err("device selftest: IO region outside 64K port space");
            }
        }
    }
    if total_res == 0 {
        return Err("device selftest: no BAR resources distributed");
    }
    if vectors_in_use() != base_in_use {
        return Err("device selftest: vector pool changed during selftest");
    }
    drop(devs);

    kprintln!("[kernel] device: model ok (vector pool 48..63 alloc/free, match rules, timeout helper)");
    Ok(())
}
