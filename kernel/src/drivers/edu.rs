//! QEMU `edu` educational PCI device driver (1234:11e8).
//!
//! QEMU 11 reworked `pci-testdev` into an eventfd-only test device without MSI
//! capabilities, so the MSI delivery self-test uses `edu` instead. BAR0 is a
//! 1 MiB MMIO register window: writing bit 0 to `IRQ_RAISE` (0x60) makes the
//! device emit an MSI when its MSI capability is enabled (otherwise it raises
//! INTx, which we never route for it); `IRQ_ACK` (0x64) clears the status bit.
//! The same device also has DMA registers (0x80..0x98), used by stage 4d.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::apic;
use crate::device::{self, Device, DeviceState, Driver, MatchRule};
use crate::interrupts;
use crate::kprintln;
use crate::pci;
use crate::sync::Completion;
use crate::time;

pub const VENDOR: u16 = 0x1234;
pub const DEVICE: u16 = 0x11E8;

const REG_ID: u64 = 0x00;
const REG_IRQ_STATUS: u64 = 0x24;
const REG_IRQ_RAISE: u64 = 0x60;
const REG_IRQ_ACK: u64 = 0x64;
const EDU_ID: u32 = 0x0100_00ED;
const IRQ_FACT: u32 = 0x1;

pub const DRIVER: Driver = Driver {
    name: "edu",
    rule: MatchRule::VendorDevice(VENDOR, DEVICE),
    probe,
};

static MSI_HITS: AtomicU32 = AtomicU32::new(0);
static MSI_FIRST: Completion = Completion::new();
static MSI_SECOND: Completion = Completion::new();

fn msi_handler() {
    let n = MSI_HITS.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 {
        MSI_FIRST.complete();
    } else if n == 2 {
        MSI_SECOND.complete();
    }
}

fn msix_handler() {}

fn read32(va: u64, off: u64) -> u32 {
    // SAFETY: BAR0 is mapped UC; the edu device requires 4-byte accesses.
    unsafe { core::ptr::read_volatile((va + off) as *const u32) }
}

fn write32(va: u64, off: u64, value: u32) {
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile((va + off) as *mut u32, value) };
}

/// Bind probe: enable memory decoding and check the ID register.
pub fn probe(dev: &mut Device) -> Result<(), &'static str> {
    let addr = dev.pci;
    let bar0 = *dev.find_mmio(0).ok_or("edu: BAR0 MMIO not mapped")?;
    pci::enable_mem(addr);
    // QEMU routes MSI writes through the device's bus-master address space,
    // which stays disabled until PCI_COMMAND_MASTER is set; the DMA engine
    // used in stage 4d needs bus mastering as well.
    pci::enable_bus_master(addr);
    if read32(bar0.va, REG_ID) != EDU_ID {
        return Err("edu: unexpected ID register");
    }
    Ok(())
}

/// MSI delivery self-test on the APIC backend (legacy PIC prints a skip line):
/// two separate MSI deliveries on vector 48 through `edu`, then MSI-X table
/// programming on the first enumerated device that exposes MSI-X. Machines
/// without an `edu` device (e.g. VMware) skip the delivery part only.
pub fn selftest() -> Result<(), &'static str> {
    if interrupts::backend() != interrupts::Backend::Apic {
        kprintln!("[kernel] irq: msi skipped (legacy PIC backend)");
        return Ok(());
    }

    let hits = edu_msi_selftest()?;

    // ---- MSI-X: program entry 0 on the first device that exposes MSI-X ----
    let msix_target = device::with_devices(|devs| {
        for d in devs.iter() {
            let Some(info) = pci::msix_info(d.pci) else {
                continue;
            };
            let Some(region) = d.find_mmio(info.table_bar) else {
                continue;
            };
            let end = info.table_offset as u64 + (info.entries as u64) * 16;
            if end <= region.len {
                return Some((
                    d.pci,
                    d.vendor,
                    d.device,
                    region.va + info.table_offset as u64,
                    info.entries,
                ));
            }
        }
        None
    });

    let msix_note: &'static str;
    if let Some((maddr, vendor, dev_id, table_va, entries)) = msix_target {
        let v2 = device::alloc_vector()?;
        interrupts::register_vector(v2, msix_handler)?;
        pci::enable_mem(maddr);
        pci::enable_bus_master(maddr);
        let dest = apic::lapic_id();
        pci::enable_msix(maddr, table_va, 0, dest, v2)?;
        let entry = pci::read_msix_entry(table_va, 0);
        let want_addr = pci::MSI_ADDR_BASE | ((dest as u32) << 12);
        if entry.addr_lo != want_addr
            || entry.addr_hi != 0
            || entry.data != v2 as u32
            || entry.vector_ctrl & 0x1 != 0
        {
            pci::disable_msix(maddr).ok();
            interrupts::unregister_vector(v2);
            device::free_vector(v2).ok();
            return Err("edu selftest: MSI-X table entry readback mismatch");
        }
        let cap = pci::msix_info(maddr).map(|i| i.cap).unwrap_or(0);
        let ctrl = pci::read16(maddr, cap + 0x2);
        if ctrl & (1 << 15) == 0 || ctrl & (1 << 14) != 0 {
            pci::disable_msix(maddr).ok();
            interrupts::unregister_vector(v2);
            device::free_vector(v2).ok();
            return Err("edu selftest: MSI-X enable/function-mask bits wrong");
        }
        pci::disable_msix(maddr)?;
        if pci::read16(maddr, cap + 0x2) & (1 << 15) != 0 {
            return Err("edu selftest: MSI-X still enabled after disable");
        }
        interrupts::unregister_vector(v2);
        device::free_vector(v2)?;
        kprintln!(
            "[kernel] irq: msi-x table ok ({:04x}:{:04x} entry 0 of {} programmed, delivery not triggered)",
            vendor,
            dev_id,
            entries
        );
        msix_note = "msi-x table ok";
    } else {
        kprintln!("[kernel] irq: msi-x skipped (no MSI-X device)");
        msix_note = "msi-x skipped (no MSI-X device)";
    }

    if let Some(hits) = hits {
        kprintln!(
            "[kernel] irq: msi ok (edu 1234:11e8 vector 48, {} interrupts, {})",
            hits,
            msix_note
        );
    }
    Ok(())
}

/// MSI part of the self-test: two separate deliveries on vector 48 through
/// `edu`. Returns `Ok(None)` (after a skip line) when the machine has no
/// `edu` device, so MSI-X programming is still exercised.
fn edu_msi_selftest() -> Result<Option<u32>, &'static str> {
    let target = device::with_devices(|devs| {
        devs.iter()
            .find(|d| d.vendor == VENDOR && d.device == DEVICE)
            .map(|d| (d.pci, d.state, d.find_mmio(0).map(|m| m.va)))
    });
    let Some((addr, state, bar0)) = target else {
        kprintln!("[kernel] irq: msi skipped (no edu device enumerated)");
        return Ok(None);
    };
    let Some(bar0_va) = bar0 else {
        return Err("edu selftest: edu BAR0 not mapped");
    };
    if state != DeviceState::Bound {
        return Err("edu selftest: edu device not bound");
    }
    let msi_off = pci::cap_offset(addr, pci::CAP_MSI).ok_or("edu selftest: edu has no MSI capability")?;

    let vector = device::alloc_vector()?;
    if vector != interrupts::VECTOR_BASE {
        let _ = device::free_vector(vector);
        return Err("edu selftest: expected vector 48 from an empty pool");
    }
    interrupts::register_vector(vector, msi_handler)?;
    let dest = apic::lapic_id();
    pci::enable_msi(addr, dest, vector)?;

    // First raise.
    write32(bar0_va, REG_IRQ_RAISE, IRQ_FACT);
    if !MSI_FIRST.wait_timeout(500) {
        return Err("edu selftest: first MSI not delivered within 500 ms");
    }
    if read32(bar0_va, REG_IRQ_STATUS) & IRQ_FACT == 0 {
        return Err("edu selftest: interrupt status not set after raise");
    }
    write32(bar0_va, REG_IRQ_ACK, IRQ_FACT);
    time::sleep_ms(20);
    if MSI_HITS.load(Ordering::Relaxed) != 1 {
        return Err("edu selftest: unexpected interrupt count after first raise");
    }

    // Second raise: the same vector is delivered again.
    write32(bar0_va, REG_IRQ_RAISE, IRQ_FACT);
    if !MSI_SECOND.wait_timeout(500) {
        return Err("edu selftest: second MSI not delivered within 500 ms");
    }
    write32(bar0_va, REG_IRQ_ACK, IRQ_FACT);
    time::sleep_ms(20);
    let hits = MSI_HITS.load(Ordering::Relaxed);
    if hits != 2 {
        return Err("edu selftest: unexpected interrupt count after second raise");
    }

    // Programmed MSI registers must read back and disable cleanly.
    let ctrl = pci::read16(addr, msi_off + 0x2);
    if ctrl & 0x1 == 0 {
        return Err("edu selftest: MSI enable bit not set");
    }
    let want_addr = pci::MSI_ADDR_BASE | ((dest as u32) << 12);
    if pci::read32(addr, msi_off + 0x4) != want_addr {
        return Err("edu selftest: MSI address register mismatch");
    }
    pci::disable_msi(addr)?;
    if pci::read16(addr, msi_off + 0x2) & 0x1 != 0 {
        return Err("edu selftest: MSI still enabled after disable");
    }
    interrupts::unregister_vector(vector);
    device::free_vector(vector)?;
    Ok(Some(hits))
}
