//! QEMU `edu` educational PCI device driver (1234:11e8).
//!
//! QEMU 11 reworked `pci-testdev` into an eventfd-only test device without MSI
//! capabilities, so the MSI delivery self-test uses `edu` instead. BAR0 is a
//! 1 MiB MMIO register window: writing bit 0 to `IRQ_RAISE` (0x60) makes the
//! device emit an MSI when its MSI capability is enabled (otherwise it raises
//! INTx, which we never route for it); `IRQ_ACK` (0x64) clears the status bit.
//! The same device also has DMA registers (0x80..0x98), used by stage 4d.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::arch::apic;
use crate::arch::interrupts;
use crate::drivers::device::{self, Device, DeviceState, Driver, MatchRule};
use crate::drivers::pci;
use crate::error::{Error, Result};
use crate::kprintln;
use crate::mm::dma::{DmaBuffer, DmaDirection};
use crate::task::sync::Completion;
use crate::task::thread;

pub const VENDOR: u16 = 0x1234;
pub const DEVICE: u16 = 0x11E8;

const REG_ID: u64 = 0x00;
const REG_IRQ_STATUS: u64 = 0x24;
const REG_IRQ_RAISE: u64 = 0x60;
const REG_IRQ_ACK: u64 = 0x64;
const REG_DMA_SRC: u64 = 0x80;
const REG_DMA_DST: u64 = 0x88;
const REG_DMA_CNT: u64 = 0x90;
const REG_DMA_CMD: u64 = 0x98;
const EDU_ID: u32 = 0x0100_00ED;
const IRQ_FACT: u32 = 0x1;
const DMA_IRQ_STATUS: u32 = 0x100;
/// Device-side DMA buffer window (offset 0x40000, 4 KiB).
const DMA_START: u64 = 0x40000;
const DMA_RUN: u32 = 0x1;
/// 1 = device -> host memory; 0 = host memory -> device.
const DMA_DIR: u32 = 0x2;
const DMA_IRQ: u32 = 0x4;
/// edu's default `dma_mask` property: 28 address bits (256 MiB).
const DMA_MASK_28: u64 = (1 << 28) - 1;

pub const DRIVER: Driver = Driver {
    name: "edu",
    rule: MatchRule::VendorDevice(VENDOR, DEVICE),
    probe,
    start_phase: device::START_PHASE_NONE,
    start_thread: None,
    poll: None,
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

/// Restore the MSI-X state the firmware left on a device after the table
/// self-test: disable MSI-X, write table entry 0 back, restore the capability
/// control register and finally the PCI command register (which carries the
/// decode, bus-master and INTx-disable bits).
fn restore_msix_state(
    addr: pci::PciAddr,
    cap: u8,
    table_va: u64,
    orig_entry: &pci::MsixEntry,
    orig_ctrl: u16,
    orig_cmd: u16,
) {
    pci::disable_msix(addr).ok();
    pci::write_msix_entry(table_va, 0, orig_entry);
    pci::write16(addr, cap + 0x2, orig_ctrl);
    pci::set_command(addr, orig_cmd);
}

fn read32(va: u64, off: u64) -> u32 {
    // SAFETY: BAR0 is mapped UC; the edu device requires 4-byte accesses.
    unsafe { core::ptr::read_volatile((va + off) as *const u32) }
}

fn write32(va: u64, off: u64, value: u32) {
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile((va + off) as *mut u32, value) };
}

/// Bind probe: enable memory decoding and check the ID register.
pub fn probe(dev: &mut Device) -> Result<()> {
    let addr = dev.pci;
    let bar0 = *dev
        .find_mmio(0)
        .ok_or(Error::missing("edu: BAR0 MMIO not mapped"))?;
    pci::enable_mem(addr);
    // QEMU routes MSI writes through the device's bus-master address space,
    // which stays disabled until PCI_COMMAND_MASTER is set; the DMA engine
    // used in stage 4d needs bus mastering as well.
    pci::enable_bus_master(addr);
    if read32(bar0.va, REG_ID) != EDU_ID {
        return Err(Error::hardware("edu: unexpected ID register"));
    }
    Ok(())
}

/// MSI delivery self-test on the APIC backend (legacy PIC prints a skip line):
/// two separate MSI deliveries on vector 48 through `edu`, then MSI-X table
/// programming on the first enumerated device that exposes MSI-X. Machines
/// without an `edu` device (e.g. VMware) skip the delivery part only.
pub fn selftest() -> Result<()> {
    if interrupts::backend() != interrupts::Backend::Apic {
        kprintln!("[kernel] irq: msi skipped (legacy PIC backend)");
        crate::report!("irq.msi", "skipped");
        return Ok(());
    }

    let hits = edu_msi_selftest()?;

    // ---- MSI-X: program entry 0 on the first device that exposes MSI-X ----
    // Devices bound to a driver (e.g. xHCI) own their MSI-X table, so the
    // self-test only touches unbound devices; `any_msix` distinguishes
    // "no MSI-X hardware" from "every MSI-X device is owned by a driver".
    let (msix_target, any_msix) = device::with_devices(|devs| {
        let mut any = false;
        for d in devs.iter() {
            let Some(info) = pci::msix_info(d.pci) else {
                continue;
            };
            any = true;
            if d.state == DeviceState::Bound {
                continue;
            }
            let Some(region) = d.find_mmio(info.table_bar) else {
                continue;
            };
            let end = info.table_offset as u64 + (info.entries as u64) * 16;
            if end <= region.len {
                return (
                    Some((
                        d.pci,
                        d.vendor,
                        d.device,
                        region.va + info.table_offset as u64,
                        info.entries,
                    )),
                    any,
                );
            }
        }
        (None, any)
    });

    let msix_note: &'static str;
    if let Some((maddr, vendor, dev_id, table_va, entries)) = msix_target {
        // Save the firmware state of everything the probe touches (table
        // entry 0, MSI-X capability control, PCI command register) so it can
        // be put back verbatim after the readback checks.
        let info = pci::msix_info(maddr)
            .ok_or(Error::missing("edu selftest: MSI-X capability vanished"))?;
        let orig_entry = pci::read_msix_entry(table_va, 0);
        let orig_ctrl = pci::read16(maddr, info.cap + 0x2);
        let orig_cmd = pci::command(maddr);

        let v2 = interrupts::alloc_vector_with_handler(msix_handler)?;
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
            restore_msix_state(maddr, info.cap, table_va, &orig_entry, orig_ctrl, orig_cmd);
            crate::error::best_effort(interrupts::free_vector_with_handler(v2));
            return Err(Error::corrupt(
                "edu selftest: MSI-X table entry readback mismatch",
            ));
        }
        let ctrl = pci::read16(maddr, info.cap + 0x2);
        if ctrl & (1 << 15) == 0 || ctrl & (1 << 14) != 0 {
            restore_msix_state(maddr, info.cap, table_va, &orig_entry, orig_ctrl, orig_cmd);
            crate::error::best_effort(interrupts::free_vector_with_handler(v2));
            return Err(Error::corrupt(
                "edu selftest: MSI-X enable/function-mask bits wrong",
            ));
        }
        pci::disable_msix(maddr)?;
        if pci::read16(maddr, info.cap + 0x2) & (1 << 15) != 0 {
            restore_msix_state(maddr, info.cap, table_va, &orig_entry, orig_ctrl, orig_cmd);
            crate::error::best_effort(interrupts::free_vector_with_handler(v2));
            return Err(Error::corrupt(
                "edu selftest: MSI-X still enabled after disable",
            ));
        }
        // Put entry 0, the capability control register and the command
        // register back exactly as firmware had them, then verify.
        restore_msix_state(maddr, info.cap, table_va, &orig_entry, orig_ctrl, orig_cmd);
        let back = pci::read_msix_entry(table_va, 0);
        if back.addr_lo != orig_entry.addr_lo
            || back.addr_hi != orig_entry.addr_hi
            || back.data != orig_entry.data
            || back.vector_ctrl != orig_entry.vector_ctrl
            || pci::read16(maddr, info.cap + 0x2) != orig_ctrl
            || pci::command(maddr) != orig_cmd
        {
            crate::error::best_effort(interrupts::free_vector_with_handler(v2));
            return Err(Error::corrupt("edu selftest: MSI-X state not restored"));
        }
        interrupts::free_vector_with_handler(v2)?;
        kprintln!(
            "[kernel] irq: msi-x table ok ({:04x}:{:04x} entry 0 of {} programmed, delivery not triggered)",
            vendor,
            dev_id,
            entries
        );
        msix_note = "msi-x table ok";
        crate::report!("irq.msix", "table_ok");
    } else if any_msix {
        kprintln!("[kernel] irq: msi-x skipped (all MSI-X devices bound to drivers)");
        msix_note = "msi-x skipped (all MSI-X devices bound to drivers)";
        crate::report!("irq.msix", "skipped_bound");
    } else {
        kprintln!("[kernel] irq: msi-x skipped (no MSI-X device)");
        msix_note = "msi-x skipped (no MSI-X device)";
        crate::report!("irq.msix", "no_device");
    }

    if let Some(hits) = hits {
        kprintln!(
            "[kernel] irq: msi ok (edu 1234:11e8 vector 48, {} interrupts, {})",
            hits,
            msix_note
        );
        crate::report!("irq.msi_hits", "{}", hits);
        crate::report!("irq.msi", "ok");
    } else {
        crate::report!("irq.msi", "skipped");
    }
    Ok(())
}

/// MSI part of the self-test: two separate deliveries on vector 48 through
/// `edu`. Returns `Ok(None)` (after a skip line) when the machine has no
/// `edu` device, so MSI-X programming is still exercised.
fn edu_msi_selftest() -> Result<Option<u32>> {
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
        return Err(Error::missing("edu selftest: edu BAR0 not mapped"));
    };
    if state != DeviceState::Bound {
        return Err(Error::missing("edu selftest: edu device not bound"));
    }
    let msi_off = pci::cap_offset(addr, pci::CAP_MSI)
        .ok_or(Error::missing("edu selftest: edu has no MSI capability"))?;
    // Save the firmware state we are about to change so it can be restored.
    let orig_msi_ctrl = pci::read16(addr, msi_off + 0x2);
    let orig_cmd = pci::command(addr);

    let vector = interrupts::alloc_vector_with_handler(msi_handler)?;
    if vector != interrupts::VECTOR_BASE {
        crate::error::best_effort(interrupts::free_vector_with_handler(vector));
        return Err(Error::corrupt(
            "edu selftest: expected vector 48 from an empty pool",
        ));
    }
    let dest = apic::lapic_id();
    pci::enable_msi(addr, dest, vector)?;

    // First raise.
    write32(bar0_va, REG_IRQ_RAISE, IRQ_FACT);
    if !MSI_FIRST.wait_timeout(500) {
        return Err(Error::timeout(
            "edu selftest: first MSI not delivered within 500 ms",
        ));
    }
    if read32(bar0_va, REG_IRQ_STATUS) & IRQ_FACT == 0 {
        return Err(Error::corrupt(
            "edu selftest: interrupt status not set after raise",
        ));
    }
    write32(bar0_va, REG_IRQ_ACK, IRQ_FACT);
    thread::sleep_ms(20);
    if MSI_HITS.load(Ordering::Relaxed) != 1 {
        return Err(Error::corrupt(
            "edu selftest: unexpected interrupt count after first raise",
        ));
    }

    // Second raise: the same vector is delivered again.
    write32(bar0_va, REG_IRQ_RAISE, IRQ_FACT);
    if !MSI_SECOND.wait_timeout(500) {
        return Err(Error::timeout(
            "edu selftest: second MSI not delivered within 500 ms",
        ));
    }
    write32(bar0_va, REG_IRQ_ACK, IRQ_FACT);
    thread::sleep_ms(20);
    let hits = MSI_HITS.load(Ordering::Relaxed);
    if hits != 2 {
        return Err(Error::corrupt(
            "edu selftest: unexpected interrupt count after second raise",
        ));
    }

    // Programmed MSI registers must read back and disable cleanly.
    let ctrl = pci::read16(addr, msi_off + 0x2);
    if ctrl & 0x1 == 0 {
        return Err(Error::corrupt("edu selftest: MSI enable bit not set"));
    }
    let want_addr = pci::MSI_ADDR_BASE | ((dest as u32) << 12);
    if pci::read32(addr, msi_off + 0x4) != want_addr {
        return Err(Error::corrupt(
            "edu selftest: MSI address register mismatch",
        ));
    }
    pci::disable_msi(addr)?;
    if pci::read16(addr, msi_off + 0x2) & 0x1 != 0 {
        return Err(Error::corrupt(
            "edu selftest: MSI still enabled after disable",
        ));
    }
    pci::write16(addr, msi_off + 0x2, orig_msi_ctrl);
    pci::set_command(addr, orig_cmd);
    interrupts::free_vector_with_handler(vector)?;
    Ok(Some(hits))
}

/// Program one edu DMA transfer and wait for its completion status bit.
/// `ToDevice` copies host memory -> device buffer window (`src` = host phys,
/// `dst` = offset inside the window); `FromDevice` copies the other way.
/// The engine runs asynchronously and raises the DMA_IRQ status bit (0x100)
/// about 100 ms later.
fn dma_transfer(bar0_va: u64, dir: DmaDirection, src: u64, dst: u64, cnt: u32) -> Result<()> {
    let dir_bit = match dir {
        DmaDirection::ToDevice => 0,
        DmaDirection::FromDevice => DMA_DIR,
        DmaDirection::Bidirectional => {
            return Err(Error::unsupported(
                "edu dma: bidirectional transfer not supported",
            ))
        }
    };
    // A previous transfer must have finished: QEMU clears the RUN bit itself
    // and ignores register writes while RUN is set.
    if !device::poll_until(500, || read32(bar0_va, REG_DMA_CMD) & DMA_RUN == 0) {
        return Err(Error::conflict("edu dma: engine still busy"));
    }
    write32(bar0_va, REG_DMA_SRC, src as u32);
    write32(bar0_va, REG_DMA_DST, dst as u32);
    write32(bar0_va, REG_DMA_CNT, cnt);
    write32(bar0_va, REG_DMA_CMD, DMA_RUN | DMA_IRQ | dir_bit);
    if !device::poll_until(1000, || {
        read32(bar0_va, REG_IRQ_STATUS) & DMA_IRQ_STATUS != 0
    }) {
        return Err(Error::timeout("edu dma: transfer timed out"));
    }
    write32(bar0_va, REG_IRQ_ACK, DMA_IRQ_STATUS);
    if read32(bar0_va, REG_IRQ_STATUS) & DMA_IRQ_STATUS != 0 {
        return Err(Error::hardware("edu dma: DMA_IRQ status did not clear"));
    }
    Ok(())
}

/// DMA round-trip self-test through the edu DMA engine: host buffer ->
/// device buffer window (0x40000) -> host buffer, verified byte for byte.
/// Completion is polled through IRQ_STATUS, so this works on both interrupt
/// backends; skipped when no edu device is present or the allocated buffer
/// lies outside edu's 28-bit DMA mask.
pub fn dma_selftest() -> Result<()> {
    let target = device::with_devices(|devs| {
        devs.iter()
            .find(|d| d.vendor == VENDOR && d.device == DEVICE)
            .map(|d| (d.state, d.find_mmio(0).map(|m| m.va)))
    });
    let Some((state, bar0)) = target else {
        kprintln!("[kernel] dma: edu copy skipped (no edu device enumerated)");
        crate::report!("dma.edu", "no_device");
        return Ok(());
    };
    let Some(bar0_va) = bar0 else {
        return Err(Error::missing("edu dma: BAR0 not mapped"));
    };
    if state != DeviceState::Bound {
        return Err(Error::missing("edu dma: edu device not bound"));
    }

    let buf = DmaBuffer::alloc(1)?;
    let phys = buf.phys();
    let len: usize = 256;
    if phys & !DMA_MASK_28 != 0 || phys + (len as u64) - 1 > DMA_MASK_28 {
        crate::error::best_effort(buf.free());
        kprintln!(
            "[kernel] dma: edu copy skipped (buffer {:#x} outside 28-bit dma_mask)",
            phys
        );
        crate::report!("dma.edu", "out_of_mask");
        return Ok(());
    }

    let pattern = |i: usize| -> u8 { (i as u8).wrapping_mul(37).wrapping_add(0x5A) };
    let ptr = buf.virt_ptr();
    buf.zero();
    for i in 0..len {
        // SAFETY: `buf` owns one page mapped through the direct map.
        unsafe { core::ptr::write_volatile(ptr.add(i), pattern(i)) };
    }

    // Host -> device: the device reads host memory into its internal buffer.
    dma_transfer(bar0_va, DmaDirection::ToDevice, phys, DMA_START, len as u32)?;

    // Scrub the host buffer so the return transfer must really write it.
    buf.zero();
    for i in 0..len {
        // SAFETY: as above.
        if unsafe { core::ptr::read_volatile(ptr.add(i)) } != 0 {
            return Err(Error::corrupt("edu dma: host buffer scrub failed"));
        }
    }

    // Device -> host: the device writes its buffer back to host memory.
    dma_transfer(
        bar0_va,
        DmaDirection::FromDevice,
        DMA_START,
        phys,
        len as u32,
    )?;

    for i in 0..len {
        // SAFETY: as above.
        let got = unsafe { core::ptr::read_volatile(ptr.add(i)) };
        if got != pattern(i) {
            return Err(Error::corrupt("edu dma: round-trip data mismatch"));
        }
    }
    // The transfer length must be honoured: the next byte stays zero.
    // SAFETY: offset `len` is still inside the page owned by `buf`.
    if unsafe { core::ptr::read_volatile(ptr.add(len)) } != 0 {
        return Err(Error::corrupt(
            "edu dma: transfer wrote past requested length",
        ));
    }

    buf.free()?;
    kprintln!(
        "[kernel] dma: edu copy ok ({} bytes host->device->host via edu DMA, dma_mask 28-bit, irq 0x100 acked)",
        len
    );
    crate::report!("dma.edu", "ok");
    Ok(())
}
