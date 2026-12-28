//! xHCI controller lifecycle: PCI target discovery, firmware handover, reset,
//! DMA rings, MSI/MSI-X setup, port power and event-ring polling.

use super::*;

/// Result of one command TRB: completion code + Slot ID from the event.
#[derive(Clone, Copy)]
pub(super) struct Completion {
    pub(super) code: u32,
    pub(super) slot_id: u32,
}

/// Result of one Transfer Event on the default control endpoint (EP0).
#[derive(Clone, Copy)]
pub(super) struct TransferDone {
    pub(super) slot_id: u8,
    pub(super) ep_id: u8,
    pub(super) code: u32,
    pub(super) residual: u32,
}

/// A TRB ring in one 4 KiB page: `slots` usable entries followed by the Link
/// TRB (TC=1) at index `slots` that wraps back to entry 0. The command ring
/// and EP0 rings use 255 slots; HID interrupt-IN rings use 16.
pub(super) struct TrbRing {
    pub(super) buf: DmaBuffer,
    pub(super) phys: u64,
    pub(super) slots: usize,
    pub(super) enqueue: usize,
    pub(super) cycle: u32,
}

impl TrbRing {
    pub(super) fn new(slots: usize) -> Result<Self> {
        if slots == 0 || (slots + 1) * 16 > boot_abi::PAGE_SIZE as usize {
            return Err(Error::invalid("xhci: TRB ring does not fit one page"));
        }
        let buf = DmaBuffer::alloc(1)?;
        buf.zero();
        let phys = buf.phys();
        Ok(Self {
            buf,
            phys,
            slots,
            enqueue: 0,
            cycle: 1,
        })
    }

    /// Append one TRB (`ctrl` holds type and flags, cycle is added here).
    /// Writes the Link TRB and flips the cycle when wrapping. Returns the
    /// physical address of the TRB just written.
    pub(super) fn push(&mut self, d0: u32, d1: u32, d2: u32, ctrl: u32) -> u64 {
        if self.enqueue >= self.slots {
            let link = self.phys;
            let lctrl = (TRB_LINK << TRB_TYPE_SHIFT) | LINK_TC | self.cycle;
            write_trb(
                &self.buf,
                self.slots,
                link as u32,
                (link >> 32) as u32,
                0,
                lctrl,
            );
            self.enqueue = 0;
            self.cycle ^= 1;
        }
        let ptr = self.phys + (self.enqueue as u64) * 16;
        write_trb(&self.buf, self.enqueue, d0, d1, d2, ctrl | self.cycle);
        self.enqueue += 1;
        ptr
    }

    /// Zero the ring and restart at entry 0 with cycle 1 (endpoint recovery).
    /// Only call while the endpoint is stopped.
    pub(super) fn reset(&mut self) {
        self.buf.zero();
        self.enqueue = 0;
        self.cycle = 1;
    }
}

/// Runtime state of one controller. Holds the DMA rings so they stay alive
/// for the controller's lifetime.
pub(super) struct Controller {
    pub(super) op: u64,
    pub(super) rt: u64,
    pub(super) db: u64,
    pub(super) max_slots: usize,
    pub(super) max_intrs: usize,
    pub(super) max_ports: usize,
    pub(super) ctx_size: usize,
    pub(super) ac64: bool,
    pub(super) vector: Option<u8>,
    pub(super) irq_mode: &'static str,
    /// Device Context Base Address Array (entry 0 reserved, 1..=MaxSlots).
    pub(super) dcbaa: DmaBuffer,
    pub(super) cmd_ring: DmaBuffer,
    /// Event Ring Segment Table (1 entry).
    pub(super) _erst: DmaBuffer,
    pub(super) event_ring: DmaBuffer,
    /// Scratchpad Buffer Array (DCBAA[0]) and the scratchpad pages it points
    /// to. Real controllers require them (`HCSPARAMS2`); kept alive here.
    pub(super) _sp_array: Option<DmaBuffer>,
    pub(super) _scratch: Vec<DmaBuffer>,
    pub(super) cmd_enqueue: usize,
    pub(super) cmd_cycle: u32,
    pub(super) ev_dequeue: usize,
    pub(super) ev_cycle: u32,
    /// Physical address of the command TRB we are waiting for, if any.
    pub(super) pending_cmd: Option<u64>,
    pub(super) last_completion: Option<Completion>,
    pub(super) last_transfer: Option<TransferDone>,
    pub(super) events_total: u64,
    pub(super) cmd_count: u64,
    /// Enumerated devices (stage 5c) and configured HID endpoints (5d).
    pub(super) devices: Vec<UsbDevice>,
    pub(super) endpoints: Vec<HidEndpoint>,
    pointers: Vec<input::UsbPointer>,
    /// HID interfaces found but skipped during enumeration (diagnostics,
    /// selftest builds only).
    #[cfg(feature = "selftest")]
    pub(super) skipped_hid: Vec<SkippedHid>,
    /// Hubs found during enumeration and their downstream port state.
    #[cfg(feature = "selftest")]
    pub(super) hubs: Vec<HubDiag>,
}

/// Snapshot of one bound controller used by `init()`.
pub(super) struct Target {
    pub(super) dev_index: usize,
    pub(super) pci: pci::PciAddr,
    pub(super) vendor: u16,
    pub(super) device: u16,
    pub(super) bar0: MmioRegion,
    pub(super) msix_table: Option<u64>,
}

/// Collect every PCI function bound to the xHCI driver (device-table order).
/// Real machines (AMD Ryzen laptops in particular) expose two controllers:
/// one for the USB3 ports and one for the USB2 ports. The keyboard and mouse
/// are usually on the USB2 controller, so bringing up only the first one
/// finds 0 devices.
pub(super) fn find_controllers() -> Vec<Target> {
    device::with_devices(|devs| {
        devs.iter()
            .enumerate()
            .filter(|(_, d)| d.driver == Some("xhci"))
            .filter_map(|(index, d)| {
                d.driver_data::<XhciDevice>().map(|inst| Target {
                    dev_index: index,
                    pci: inst.pci,
                    vendor: inst.vendor,
                    device: inst.device,
                    bar0: inst.bar0,
                    msix_table: inst.msix_table,
                })
            })
            .collect()
    })
}

/// Take the controller away from firmware (BIOS/SMM) through the Legacy
/// Support extended capability. Returns a short status for the report:
/// "absent" (no capability), "handover" (BIOS released it), "forced" (1 s
/// timeout, BIOS ownership cleared by hand), or "owned" (firmware did not
/// claim it). Firmware SMIs are disabled in every case.
pub(super) fn legacy_handover(bar0_va: u64, bar0_len: u64, hccparams1: u32) -> &'static str {
    let xecp = (hccparams1 >> 16) & 0xFFFF;
    if xecp == 0 {
        return "absent";
    }
    let mut off = (xecp as u64) << 2;
    let mut guard = 0u32;
    let legacy = loop {
        if off == 0 || off + 8 > bar0_len || guard >= 64 {
            break None;
        }
        let hdr = read32(bar0_va, off);
        if hdr == 0xFFFF_FFFF {
            break None;
        }
        if hdr & EXT_CAP_ID_MASK == EXT_CAP_LEGACY {
            break Some(off);
        }
        let next = ((hdr >> EXT_CAP_NEXT_SHIFT) & 0xFF) as u64;
        if next == 0 {
            break None;
        }
        off += next << 2;
        guard += 1;
    };
    let Some(off) = legacy else {
        return "absent";
    };

    let val = read32(bar0_va, off);
    let status = if val & LEGACY_BIOS_OWNED != 0 {
        write32(bar0_va, off, val | LEGACY_OS_OWNED);
        if device::wait_until(1_000_000, || read32(bar0_va, off) & LEGACY_BIOS_OWNED == 0) {
            "handover"
        } else {
            // Buggy firmware: take ownership anyway (same fallback as Linux).
            let now = read32(bar0_va, off);
            write32(bar0_va, off, (now | LEGACY_OS_OWNED) & !LEGACY_BIOS_OWNED);
            "forced"
        }
    } else {
        write32(bar0_va, off, val | LEGACY_OS_OWNED);
        "owned"
    };

    // Disable BIOS SMIs and clear pending SMI events.
    let ctrl = read32(bar0_va, off + 4);
    write32(
        bar0_va,
        off + 4,
        (ctrl & LEGACY_DISABLE_SMI) | LEGACY_SMI_EVENTS,
    );
    status
}

/// Per-controller facts collected by `bring_up()`, aggregated by `init()`.
#[derive(Clone, Copy)]
pub(super) struct CtrlSummary {
    pub(super) legacy: &'static str,
    pub(super) version: u16,
    pub(super) slots: usize,
    pub(super) intrs: usize,
    pub(super) ports: usize,
    pub(super) connected: usize,
    pub(super) ctx_size: usize,
    pub(super) ac64: bool,
    pub(super) irq_mode: &'static str,
    pub(super) vector: u8,
    pub(super) scratchpads: usize,
    pub(super) devices: usize,
    pub(super) hid: usize,
    pub(super) kbd: usize,
    pub(super) mouse: usize,
    pub(super) kbd_ep: u8,
    pub(super) kbd_mps: u16,
    pub(super) mouse_ep: u8,
    pub(super) mouse_mps: u16,
    pub(super) configured: usize,
    pub(super) kbd_ready: bool,
    pub(super) mouse_ready: bool,
    pub(super) ep_trbs: usize,
}

/// Virtual address of MSI-X table entry 0, when the table is mapped.
pub(super) fn msix_table_va(dev: &Device) -> Option<u64> {
    let info = pci::msix_info(dev.pci)?;
    let r = dev.find_mmio(info.table_bar)?;
    let end = info.table_offset as u64 + (info.entries as u64) * 16;
    if info.entries >= 1 && end <= r.len {
        Some(r.va + info.table_offset as u64)
    } else {
        None
    }
}

/// Reset and start every xHCI controller bound to the driver, then run a
/// No-Op command on each and enumerate its ports. Runs from a thread context
/// with interrupts enabled, after the self-tests. A failure on one controller
/// is logged and does not stop the others: AMD laptops expose a USB3 and a
/// USB2 controller, and the keyboard/mouse are usually on the USB2 one.
pub fn init() -> Result<()> {
    let targets = find_controllers();
    if targets.is_empty() {
        kprintln!("[xhci] skipped (no xHCI controller)");
        crate::report!("xhci.present", "0");
        report_no_usb();
        return Ok(());
    }
    let mut sums: Vec<CtrlSummary> = Vec::new();
    for t in targets.iter() {
        if sums.len() >= MAX_CONTROLLERS {
            kprintln!(
                "[xhci] {:02x}:{:02x}.{} skipped (limit {} controllers)",
                t.pci.bus,
                t.pci.dev,
                t.pci.func,
                MAX_CONTROLLERS
            );
            continue;
        }
        match bring_up(t) {
            Ok(s) => sums.push(s),
            Err(e) => kprintln!(Error;
                "[xhci] {:02x}:{:02x}.{} init failed: {}",
                t.pci.bus,
                t.pci.dev,
                t.pci.func,
                e
            ),
        }
    }
    if sums.is_empty() {
        kprintln!("[xhci] no controller came up");
        crate::report!("xhci.present", "0");
        report_no_usb();
        return Ok(());
    }

    // Aggregate report keys. With a single controller (QEMU) these are the
    // per-controller values; with two the capacity keys come from the first
    // controller and the port/device counts are sums.
    let first = sums[0];
    let ports: usize = sums.iter().map(|s| s.ports).sum();
    let connected: usize = sums.iter().map(|s| s.connected).sum();
    let devices: usize = sums.iter().map(|s| s.devices).sum();
    let hid: usize = sums.iter().map(|s| s.hid).sum();
    let kbd: usize = sums.iter().map(|s| s.kbd).sum();
    let mouse: usize = sums.iter().map(|s| s.mouse).sum();
    let configured: usize = sums.iter().map(|s| s.configured).sum();
    let ep_trbs: usize = sums.iter().map(|s| s.ep_trbs).sum();
    let kbd_ready = sums.iter().any(|s| s.kbd_ready);
    let mouse_ready = sums.iter().any(|s| s.mouse_ready);
    let kbd_info = sums
        .iter()
        .find(|s| s.kbd_ep != 0)
        .copied()
        .unwrap_or(first);
    let mouse_info = sums
        .iter()
        .find(|s| s.mouse_ep != 0)
        .copied()
        .unwrap_or(first);
    let irq_hits = IRQ_COUNT.load(Ordering::Relaxed);

    crate::report!("xhci.present", "1");
    crate::report!("xhci.controllers", "{}", sums.len());
    crate::report!("xhci.legacy", "{}", first.legacy);
    crate::report!("xhci.scratchpads", "{}", first.scratchpads);
    crate::report!(
        "xhci.version",
        "{}.{}",
        (first.version >> 8) & 0xFF,
        first.version & 0xFF
    );
    crate::report!("xhci.slots", "{}", first.slots);
    crate::report!("xhci.intrs", "{}", first.intrs);
    crate::report!("xhci.ports", "{}", ports);
    crate::report!("xhci.connected", "{}", connected);
    crate::report!("xhci.ctx_size", "{}", first.ctx_size);
    crate::report!("xhci.ac64", "{}", u8::from(first.ac64));
    crate::report!("xhci.irq", "{}", first.irq_mode);
    crate::report!("xhci.vector", "{}", first.vector);
    crate::report!("xhci.irq_hits", "{}", irq_hits);
    crate::report!("xhci.reset", "ok");
    crate::report!("xhci.state", "running");
    crate::report!("xhci.noop", "ok");
    crate::report!("usb.devices", "{}", devices);
    crate::report!("usb.hid", "{}", hid);
    crate::report!("usb.kbd", "{}", kbd);
    crate::report!("usb.mouse", "{}", mouse);
    crate::report!("usb.kbd_ep", "{:#04x}", kbd_info.kbd_ep);
    crate::report!("usb.kbd_mps", "{}", kbd_info.kbd_mps);
    crate::report!("usb.mouse_ep", "{:#04x}", mouse_info.mouse_ep);
    crate::report!("usb.mouse_mps", "{}", mouse_info.mouse_mps);
    crate::report!("usb.configured", "{}", configured);
    crate::report!("usb.kbd_ready", "{}", u8::from(kbd_ready));
    crate::report!("usb.mouse_ready", "{}", u8::from(mouse_ready));
    crate::report!("usb.ep_trbs", "{}", ep_trbs);
    Ok(())
}

/// Bring up one controller and enumerate its devices. Returns the summary
/// that `init()` aggregates. On error the partially initialised controller
/// is detached from its device again.
pub(super) fn bring_up(t: &Target) -> Result<CtrlSummary> {
    let Some(ci) =
        (0..MAX_CONTROLLERS).find(|&slot| SLOT_DEVICE[slot].load(Ordering::Acquire) == usize::MAX)
    else {
        return Err(Error::exhausted("xhci: controller table full"));
    };
    match bring_up_inner(t, ci) {
        Ok(s) => Ok(s),
        Err(e) => {
            device::with_driver_data_mut::<XhciDevice, _>(t.dev_index, |d| {
                d.ctrl = None;
                d.slot = 0;
            });
            SLOT_DEVICE[ci].store(usize::MAX, Ordering::Release);
            OP_BASE[ci].store(0, Ordering::Release);
            IR0_BASE[ci].store(0, Ordering::Release);
            Err(e)
        }
    }
}

pub(super) fn bring_up_inner(t: &Target, ci: usize) -> Result<CtrlSummary> {
    let bar0 = t.bar0;

    // ---- capability registers ---------------------------------------------
    let cap = read32(bar0.va, CAP_CAPLENGTH);
    let caplen = (cap & 0xFF) as u64;
    let version = (cap >> 16) as u16;
    let hcsparams1 = read32(bar0.va, CAP_HCSPARAMS1);
    let max_slots = (hcsparams1 & 0xFF) as usize;
    let max_intrs = ((hcsparams1 >> 8) & 0xFF) as usize;
    let max_ports = ((hcsparams1 >> 24) & 0xFF) as usize;
    let hccparams1 = read32(bar0.va, CAP_HCCPARAMS1);
    let ac64 = hccparams1 & 1 != 0;
    let ctx_size = if hccparams1 & (1 << 2) != 0 { 64 } else { 32 };
    let dboff = read32(bar0.va, CAP_DBOFF) as u64;
    let rtsoff = read32(bar0.va, CAP_RTSOFF) as u64;
    let op = bar0.va + caplen;
    let db = bar0.va + dboff;
    let rt = bar0.va + rtsoff;
    let ir0 = rt + RT_IR0;

    kprintln!(
        "[xhci] controller {}: {:02x}:{:02x}.{} {:04x}:{:04x}",
        ci,
        t.pci.bus,
        t.pci.dev,
        t.pci.func,
        t.vendor,
        t.device
    );
    OP_BASE[ci].store(op, Ordering::Release);
    IR0_BASE[ci].store(ir0, Ordering::Release);
    EVENT_PENDING.store(false, Ordering::Release);
    if ci == 0 {
        IRQ_COUNT.store(0, Ordering::Release);
    }

    // ---- firmware handover + wait for CNR ----------------------------------
    let legacy_status = legacy_handover(bar0.va, bar0.len, hccparams1);
    if legacy_status == "absent" {
        kprintln!("[xhci] no legacy support capability (firmware handover not applicable)");
    } else {
        kprintln!("[xhci] legacy support handover: {}", legacy_status);
    }
    // Best effort: the reset below waits for CNR itself and reports timeout.
    let _ = device::wait_until(5_000_000, || read32(op, OP_USBSTS) & STS_CNR == 0);

    // ---- halt + reset ------------------------------------------------------
    let usbcmd = read32(op, OP_USBCMD) & !(CMD_RS | CMD_INTE);
    write32(op, OP_USBCMD, usbcmd);
    if !device::wait_until(1_000_000, || read32(op, OP_USBSTS) & STS_HCH != 0) {
        return Err(Error::timeout("xhci: controller did not halt"));
    }
    write32(op, OP_USBCMD, CMD_HCRST);
    if !device::wait_until(1_000_000, || read32(op, OP_USBCMD) & CMD_HCRST == 0) {
        return Err(Error::timeout("xhci: controller reset did not complete"));
    }
    if !device::wait_until(1_000_000, || read32(op, OP_USBSTS) & STS_CNR == 0) {
        return Err(Error::timeout("xhci: controller not ready after reset"));
    }

    // ---- rings (kept alive in Controller) ----------------------------------
    let dcbaa = DmaBuffer::alloc_bytes((max_slots + 1) * 8)?;
    dcbaa.zero();
    // Scratchpad buffers: bits 31:27 are the low 5 bits of the count, bits
    // 25:21 the high 5 bits. The controller expects an array of 64-bit page
    // pointers at DCBAA[0]. QEMU needs 0; most real xHCI controllers need >0
    // and fail Address Device without them.
    let hcsparams2 = read32(bar0.va, CAP_HCSPARAMS2);
    let num_sp = (((hcsparams2 >> 27) & 0x1F) | (((hcsparams2 >> 21) & 0x1F) << 5)) as usize;
    let mut sp_array: Option<DmaBuffer> = None;
    let mut scratch: Vec<DmaBuffer> = Vec::new();
    if num_sp > 0 {
        let arr = DmaBuffer::alloc_bytes(num_sp * 8)?;
        arr.zero();
        scratch.reserve(num_sp);
        for i in 0..num_sp {
            let page = DmaBuffer::alloc(1)?;
            page.zero();
            // SAFETY: `arr` covers num_sp u64 entries; the ptr is the direct map.
            unsafe {
                core::ptr::write_volatile((arr.virt_ptr() as *mut u64).add(i), page.phys());
            }
            scratch.push(page);
        }
        // SAFETY: DCBAA entry 0 is reserved for the scratchpad buffer array.
        unsafe {
            core::ptr::write_volatile(dcbaa.virt_ptr() as *mut u64, arr.phys());
        }
        sp_array = Some(arr);
    }
    kprintln!("[xhci] scratchpad buffers: {}", num_sp);
    let cmd_ring = DmaBuffer::alloc(1)?;
    cmd_ring.zero();
    let erst = DmaBuffer::alloc(1)?;
    erst.zero();
    let event_ring = DmaBuffer::alloc(1)?;
    event_ring.zero();

    // ERST entry 0: event ring segment base + size in TRBs (16-byte entry).
    let ev_phys = event_ring.phys();
    // SAFETY: `erst` owns one page mapped through the direct map.
    unsafe {
        let p = erst.virt_ptr();
        core::ptr::write_volatile(p as *mut u32, ev_phys as u32);
        core::ptr::write_volatile(p.add(4) as *mut u32, (ev_phys >> 32) as u32);
        core::ptr::write_volatile(p.add(8) as *mut u32, RING_TRBS as u32);
        core::ptr::write_volatile(p.add(12) as *mut u32, 0);
    }

    write32(op, OP_CONFIG, max_slots as u32);
    write64(op, OP_DCBAAP, dcbaa.phys());
    write64(op, OP_CRCR, cmd_ring.phys() | 1); // RCS = 1
    write32(ir0, IR_IMOD, 0);
    write32(ir0, IR_ERSTSZ, ERST_ENTRIES as u32);
    write64(ir0, IR_ERSTBA, erst.phys());
    write64(ir0, IR_ERDP, ev_phys | (1 << 3)); // dequeue pointer, clear EHB

    // ---- interrupt delivery (APIC backend only; PIC has no MSI/MSI-X) -----
    // If MSI/MSI-X programming fails on a real controller, keep running and
    // fall back to polling (`drivers::poll()` drains the event ring) instead
    // of failing the whole input stack.
    let mut vector: Option<u8> = None;
    let mut irq_mode = "poll";
    if interrupts::backend() == interrupts::Backend::Apic {
        let dest = apic::lapic_id();
        if let Some(table_va) = t.msix_table {
            match interrupts::alloc_vector_with_handler(isr) {
                Ok(v) => match pci::enable_msix(t.pci, table_va, 0, dest, v) {
                    Ok(()) => {
                        vector = Some(v);
                        irq_mode = "msix";
                    }
                    Err(e) => {
                        crate::error::best_effort(interrupts::free_vector_with_handler(v));
                        kprintln!(Warn; "[xhci] MSI-X setup failed ({}), trying MSI/polling", e);
                    }
                },
                Err(e) => kprintln!(Warn;
                    "[xhci] MSI-X vector allocation failed ({}), trying MSI/polling",
                    e
                ),
            }
        }
        if vector.is_none() && pci::cap_offset(t.pci, pci::CAP_MSI).is_some() {
            match interrupts::alloc_vector_with_handler(isr) {
                Ok(v) => match pci::enable_msi(t.pci, dest, v) {
                    Ok(()) => {
                        vector = Some(v);
                        irq_mode = "msi";
                    }
                    Err(e) => {
                        crate::error::best_effort(interrupts::free_vector_with_handler(v));
                        kprintln!(Warn; "[xhci] MSI setup failed ({}), falling back to polling", e);
                    }
                },
                Err(e) => kprintln!(Warn;
                    "[xhci] MSI vector allocation failed ({}), falling back to polling",
                    e
                ),
            }
        }
    }
    // ---- start -------------------------------------------------------------
    let usbcmd = read32(op, OP_USBCMD);
    write32(op, OP_USBCMD, usbcmd | CMD_RS | CMD_INTE);
    if !device::wait_until(1_000_000, || read32(op, OP_USBSTS) & STS_HCH == 0) {
        return Err(Error::timeout("xhci: controller did not start (HCH set)"));
    }
    if !device::wait_until(1_000_000, || read32(op, OP_USBSTS) & STS_CNR == 0) {
        return Err(Error::timeout(
            "xhci: controller not ready after start (CNR)",
        ));
    }
    // Enable the interrupter once the controller is running. Writing both
    // IMAN bits enables IE and clears any stale pending bit regardless of
    // the spec/QEMU bit order (see the module docs).
    write32(ir0, IR_IMAN, IMAN_ENABLE_CLEAR);

    let controller = Controller {
        op,
        rt,
        db,
        max_slots,
        max_intrs,
        max_ports,
        ctx_size,
        ac64,
        vector,
        irq_mode,
        dcbaa,
        cmd_ring,
        _erst: erst,
        event_ring,
        _sp_array: sp_array,
        _scratch: scratch,
        cmd_enqueue: 0,
        cmd_cycle: 1,
        ev_dequeue: 0,
        ev_cycle: 1,
        pending_cmd: None,
        last_completion: None,
        last_transfer: None,
        events_total: 0,
        cmd_count: 0,
        devices: Vec::new(),
        endpoints: Vec::new(),
        pointers: alloc::vec![input::UsbPointer::default(); max_slots + 1],
        #[cfg(feature = "selftest")]
        skipped_hid: Vec::new(),
        #[cfg(feature = "selftest")]
        hubs: Vec::new(),
    };
    // Single-core kernel: controllers are guarded by IRQ-safe locks, so `Arc`
    // only provides shared ownership (no cross-thread Send bound).
    #[allow(clippy::arc_with_non_send_sync)]
    let handle = Arc::new(Mutex::new(controller));
    device::with_driver_data_mut::<XhciDevice, _>(t.dev_index, |d| {
        d.ctrl = Some(handle);
        d.slot = ci;
    });
    SLOT_DEVICE[ci].store(t.dev_index, Ordering::Release);

    // ---- No-Op command self-test -------------------------------------------
    let comp = send_command(ci, 0, 0, 0, 0, TRB_NOOP_CMD, 1_000_000)?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware(
            "xhci: No-Op command completion code not success",
        ));
    }
    // Give the interrupt handler a moment to observe the completion event.
    if vector.is_some() {
        // Observation only: a missing interrupt is covered by polling.
        let _ = device::wait_until(100_000, || IRQ_COUNT.load(Ordering::Relaxed) > 0);
    }

    // Power on all ports (PP is RW1S) and clear stale change bits before
    // counting connected ports. No USB device attached is fine (0 connected).
    power_ports(op, max_ports);
    // Real USB2 ports need up to ~100 ms after port power before CCS is
    // asserted; QEMU asserts it immediately. Wait (bounded) for any port to
    // report a connection before counting/enumerating.
    // Bounded best-effort wait: ports that are still unconnected are skipped.
    let _ = device::wait_until(200_000, || {
        (0..max_ports).any(|p| read32(op, OP_PORTSC + (p as u64) * 0x10) & PORTSC_CCS != 0)
    });
    let mut connected = 0usize;
    for port in 0..max_ports {
        let sc = read32(op, OP_PORTSC + (port as u64) * 0x10);
        if sc & PORTSC_CCS != 0 {
            connected += 1;
        }
    }

    let (slots, intrs, ports, ctx, is64, mode, vec_num, irq_hits, events, cmds) = {
        let handle = ctrl(ci)?;
        let guard = handle.lock();
        let c = &*guard;
        (
            c.max_slots,
            c.max_intrs,
            c.max_ports,
            c.ctx_size,
            c.ac64,
            c.irq_mode,
            c.vector.unwrap_or(0),
            IRQ_COUNT.load(Ordering::Relaxed),
            c.events_total,
            c.cmd_count,
        )
    };
    kprintln!(
        "[xhci] #{} {:02x}:{:02x}.{} {:04x}:{:04x} xHCI {}.{} reset/running: caplen {:#x}, slots {}, intrs {}, ports {} ({} connected), ctx {} B, AC64={}, irq {} vector {}, no-op ok ({} cmd, {} event, {} irq)",
        ci,
        t.pci.bus,
        t.pci.dev,
        t.pci.func,
        t.vendor,
        t.device,
        (version >> 8) & 0xFF,
        version & 0xFF,
        caplen,
        slots,
        intrs,
        ports,
        connected,
        ctx,
        u8::from(is64),
        mode,
        vec_num,
        cmds,
        events,
        irq_hits
    );

    // ---- stage 5c: port reset + device enumeration -------------------------
    let (devices, hid, kbd, mouse, kbd_ep, kbd_mps, mouse_ep, mouse_mps) = enumerate_ports(ci);

    // ---- stage 5d: HID endpoints configured and armed ----------------------
    let (configured, kbd_ready, mouse_ready, ep_trbs) = match ctrl(ci) {
        Ok(handle) => {
            let guard = handle.lock();
            (
                guard.endpoints.len(),
                guard.endpoints.iter().any(|e| e.has_keyboard()),
                guard.endpoints.iter().any(|e| e.has_mouse()),
                guard.endpoints.len() * HID_EP_TRBS,
            )
        }
        Err(_) => (0, false, false, 0),
    };
    if configured > 0 {
        kprintln!(
            "[usb] #{} HID ready: {} endpoint(s) configured (keyboard {}, mouse {}), {} TRBs armed",
            ci,
            configured,
            u8::from(kbd_ready),
            u8::from(mouse_ready),
            ep_trbs
        );
    }
    Ok(CtrlSummary {
        legacy: legacy_status,
        version,
        slots,
        intrs,
        ports,
        connected,
        ctx_size: ctx,
        ac64: is64,
        irq_mode: mode,
        vector: vec_num,
        scratchpads: num_sp,
        devices,
        hid,
        kbd,
        mouse,
        kbd_ep,
        kbd_mps,
        mouse_ep,
        mouse_mps,
        configured,
        kbd_ready,
        mouse_ready,
        ep_trbs,
    })
}

/// Report zero USB devices (used when no xHCI controller is available so the
/// `usb.*` report keys always exist).
pub(super) fn report_no_usb() {
    crate::report!("usb.devices", "0");
    crate::report!("usb.hid", "0");
    crate::report!("usb.kbd", "0");
    crate::report!("usb.mouse", "0");
    crate::report!("usb.kbd_ep", "0x00");
    crate::report!("usb.kbd_mps", "0");
    crate::report!("usb.mouse_ep", "0x00");
    crate::report!("usb.mouse_mps", "0");
    crate::report!("usb.configured", "0");
    crate::report!("usb.kbd_ready", "0");
    crate::report!("usb.mouse_ready", "0");
    crate::report!("usb.ep_trbs", "0");
}

/// Set PP=1 on every port that is not powered yet and clear the RW1C change
/// bits. Safe to call repeatedly; does not touch PED/PR.
pub(super) fn power_ports(op: u64, max_ports: usize) {
    for port in 0..max_ports {
        let off = OP_PORTSC + (port as u64) * 0x10;
        let sc = read32(op, off);
        if sc & PORTSC_PP == 0 {
            write32(op, off, PORTSC_PP | PORTSC_CHANGE_BITS);
            // Best effort: a port that never reports PP is skipped later.
            let _ = device::wait_until(100_000, || read32(op, off) & PORTSC_PP != 0);
        } else if sc & PORTSC_CHANGE_BITS != 0 {
            write32(op, off, PORTSC_PP | PORTSC_CHANGE_BITS);
        }
    }
}

pub(super) fn speed_name(speed: u32) -> &'static str {
    match speed {
        1 => "full speed",
        2 => "low speed",
        3 => "high speed",
        4 => "super speed",
        5 => "super speed+",
        _ => "unknown",
    }
}

/// Default control endpoint max packet size assumed for Address Device by
/// port speed (USB2 spec 9.6.6 / xHCI 4.3.4). Full-speed devices may report
/// a larger bMaxPacketSize0; the EP0 context is then updated with Evaluate
/// Context after the first 8-byte device descriptor read.
pub(super) fn ep0_mps_for_speed(speed: u32) -> u16 {
    match speed {
        3 => 64,      // high speed
        4 | 5 => 512, // super speed / super speed+
        _ => 8,       // low / full speed
    }
}

impl Controller {
    /// Append one command TRB to the command ring, returning its physical
    /// address. `slot_id` goes into bits 31:24 and `ep_id` into bits 20:16 of
    /// the control dword (0 for commands without a slot / endpoint, e.g.
    /// No-Op / Enable Slot). Closes the ring through the Link TRB (TC=1) when
    /// the enqueue pointer reaches the last slot.
    pub(super) fn enqueue_command(
        &mut self,
        slot_id: u8,
        ep_id: u8,
        d0: u32,
        d1: u32,
        d2: u32,
        trb_type: u32,
    ) -> u64 {
        if self.cmd_enqueue >= CMD_SLOTS {
            let link = self.cmd_ring.phys();
            let ctrl = (TRB_LINK << TRB_TYPE_SHIFT) | LINK_TC | self.cmd_cycle;
            write_trb(
                &self.cmd_ring,
                RING_TRBS - 1,
                link as u32,
                (link >> 32) as u32,
                0,
                ctrl,
            );
            self.cmd_enqueue = 0;
            self.cmd_cycle ^= 1;
        }
        let d3 = ((slot_id as u32) << 24)
            | ((ep_id as u32) << 16)
            | (trb_type << TRB_TYPE_SHIFT)
            | self.cmd_cycle;
        let ptr = self.cmd_ring.phys() + (self.cmd_enqueue as u64) * 16;
        write_trb(&self.cmd_ring, self.cmd_enqueue, d0, d1, d2, d3);
        self.cmd_enqueue += 1;
        ptr
    }

    /// Consume every event TRB whose cycle bit matches the consumer cycle,
    /// then acknowledge by advancing ERDP (clearing EHB), clearing
    /// `USBSTS.EINT` and `IMAN.IP` (keeping IE set). Command Completion
    /// Events fill `last_completion` (when they match `pending_cmd`),
    /// Transfer Events fill `last_transfer`. Returns the number of events
    /// processed.
    pub(super) fn poll_events(&mut self) -> usize {
        let mut processed = 0usize;
        loop {
            let (d0, d1, d2, d3) = read_trb(&self.event_ring, self.ev_dequeue);
            if d3 & 1 != self.ev_cycle {
                break;
            }
            let trb_type = (d3 >> TRB_TYPE_SHIFT) & 0x3F;
            if trb_type == TRB_CMD_COMPLETION {
                let code = (d2 >> 24) & 0xFF;
                let slot_id = (d3 >> 24) & 0xFF;
                let ptr = (d0 as u64) | ((d1 as u64) << 32);
                if self.pending_cmd == Some(ptr) {
                    self.last_completion = Some(Completion { code, slot_id });
                    self.pending_cmd = None;
                }
            } else if trb_type == TRB_TRANSFER {
                let code = (d2 >> 24) & 0xFF;
                let residual = d2 & 0x00FF_FFFF;
                let ep_id = ((d3 >> 16) & 0x1F) as u8;
                let slot_id = ((d3 >> 24) & 0xFF) as u8;
                let ptr = (d0 as u64) | ((d1 as u64) << 32);
                if ep_id == EP0_DCI {
                    // Control transfer completion: consumed by the EP0 waiter.
                    self.last_transfer = Some(TransferDone {
                        slot_id,
                        ep_id,
                        code,
                        residual,
                    });
                } else {
                    // HID interrupt-IN completion: decode the report, push
                    // the events into the input ring and re-arm the TRB.
                    self.on_hid_transfer(slot_id, ep_id, code, residual, ptr);
                }
            } else if trb_type == TRB_PORT_STATUS {
                // Port Status Change Event: stage 5c enumerates ports once at
                // boot; hot-plug handling is left for later.
            }
            processed += 1;
            self.events_total += 1;
            self.ev_dequeue += 1;
            if self.ev_dequeue >= RING_TRBS {
                self.ev_dequeue = 0;
                self.ev_cycle ^= 1;
            }
        }
        if processed > 0 {
            let erdp = self.event_ring.phys() + (self.ev_dequeue as u64) * 16;
            write64(self.rt, RT_IR0 + IR_ERDP, erdp | (1 << 3)); // clear EHB
            write32(self.op, OP_USBSTS, STS_EINT);
            write32(self.rt, RT_IR0 + IR_IMAN, IMAN_ENABLE_CLEAR);
        }
        processed
    }

    /// Handle one Transfer Event on a HID interrupt-IN endpoint: read the
    /// report from its DMA slot, decode it into unified input events (pushed
    /// into the input ring as `Source::Usb`) and re-arm the TRB. A completion
    /// code other than Success / Short Packet marks the endpoint for reset;
    /// the actual recovery runs in `poll()` outside this lock.
    pub(super) fn on_hid_transfer(
        &mut self,
        slot_id: u8,
        ep_id: u8,
        code: u32,
        residual: u32,
        trb_ptr: u64,
    ) {
        let db = self.db;
        let Some(ep) = self
            .endpoints
            .iter_mut()
            .find(|e| e.slot_id == slot_id && e.ep_dci == ep_id)
        else {
            return;
        };
        let len = ep.trb_len();
        let index = if trb_ptr >= ep.ring.phys {
            ((trb_ptr - ep.ring.phys) / 16) as usize
        } else {
            usize::MAX
        };
        if code != COMPLETION_SUCCESS && code != COMPLETION_SHORT_PACKET {
            #[cfg(feature = "selftest")]
            {
                ep.errors += 1;
            }
            ep.needs_reset = true;
            kprintln!(
                "[usb] HID ep slot {} dci {} transfer error (code {}), endpoint reset scheduled",
                slot_id,
                ep_id,
                code
            );
            return;
        }
        if index >= HID_EP_TRBS {
            // Event does not point at one of our report TRBs; nothing to read
            // or re-arm (count it in selftest builds so the anomaly shows up
            // in the stats).
            #[cfg(feature = "selftest")]
            {
                ep.errors += 1;
            }
            return;
        }
        let actual = len.saturating_sub(residual as usize).min(len);
        if actual > 0 {
            let mut buf = [0u8; HID_REPORT_SLOT];
            // SAFETY: slot `index` lies inside the page owned by `report_buf`.
            unsafe {
                let src = ep.report_buf.virt_ptr().add(index * HID_REPORT_SLOT);
                core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), actual);
            }
            ep.handle_report(&buf[..actual], &mut self.pointers[slot_id as usize]);
        }
        // Re-arm: push the next TRB pointing at the report slot this
        // completion freed (the ring enqueue position equals the completed
        // index because exactly one TRB is re-armed per completion), then
        // ring the endpoint doorbell.
        let addr = ep.report_buf.phys() + (index * HID_REPORT_SLOT) as u64;
        ep.ring.push(
            addr as u32,
            (addr >> 32) as u32,
            len as u32,
            (TRB_NORMAL << TRB_TYPE_SHIFT) | TRB_IOC,
        );
        core::sync::atomic::fence(Ordering::SeqCst);
        write32(db, slot_id as u64 * 4, ep_id as u32);
    }
}
