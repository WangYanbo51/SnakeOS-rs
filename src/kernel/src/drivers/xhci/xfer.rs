//! xHCI command and control-transfer primitives: command-ring submission,
//! EP0 Setup/Data/Status transfers, input contexts and endpoint configuration.

use super::*;

/// Issue one command TRB on the command ring (doorbell 0) and wait for its
/// Command Completion Event. Returns the completion code and Slot ID. Works
/// both with MSI/MSI-X delivery and in polled mode (legacy PIC backend).
pub(super) fn send_command(
    ci: usize,
    slot_id: u8,
    d0: u32,
    d1: u32,
    d2: u32,
    trb_type: u32,
    timeout_us: u64,
) -> Result<Completion> {
    send_command_ep(ci, slot_id, 0, d0, d1, d2, trb_type, timeout_us)
}

/// Like `send_command`, with an Endpoint ID in bits 20:16 of the command TRB
/// (used by Reset Endpoint and Set TR Dequeue Pointer).
// TRB dwords and timing are passed flat to mirror the command layout.
#[allow(clippy::too_many_arguments)]
pub(super) fn send_command_ep(
    ci: usize,
    slot_id: u8,
    ep_id: u8,
    d0: u32,
    d1: u32,
    d2: u32,
    trb_type: u32,
    timeout_us: u64,
) -> Result<Completion> {
    {
        let handle = ctrl(ci)?;
        let mut guard = handle.lock();
        let c = &mut *guard;
        let ptr = c.enqueue_command(slot_id, ep_id, d0, d1, d2, trb_type);
        c.pending_cmd = Some(ptr);
        c.last_completion = None;
        c.cmd_count += 1;
        let db = c.db;
        // Make the TRB visible before ringing the command doorbell (target 0).
        core::sync::atomic::fence(Ordering::SeqCst);
        write32(db, 0, 0);
    }
    let mut completion = None;
    let done = device::wait_until(timeout_us, || {
        let Ok(handle) = ctrl(ci) else {
            return false;
        };
        let mut guard = handle.lock();
        let c = &mut *guard;
        c.poll_events();
        match c.last_completion.take() {
            Some(cc) => {
                completion = Some(cc);
                true
            }
            None => false,
        }
    });
    if done {
        completion.ok_or(Error::internal("xhci: command completed without a code"))
    } else {
        if let Ok(handle) = ctrl(ci) {
            let mut guard = handle.lock();
            guard.pending_cmd = None;
        }
        Err(Error::timeout(
            "xhci: command timed out waiting for completion event",
        ))
    }
}

pub(super) fn completion_error(code: u32) -> Error {
    match code {
        3 => Error::hardware("xhci: babble detected (completion code 3)"),
        4 => Error::hardware("xhci: USB transaction error (completion code 4)"),
        5 => Error::hardware("xhci: TRB error (completion code 5)"),
        6 => Error::hardware("xhci: USB stall (completion code 6)"),
        _ => Error::hardware("xhci: unexpected completion code"),
    }
}

/// Wait for the Transfer Event of `(slot_id, ep_id)` and return it. Polls
/// the event ring like `send_command`, so it works with and without IRQs.
pub(super) fn wait_transfer(
    ci: usize,
    slot_id: u8,
    ep_id: u8,
    timeout_us: u64,
) -> Result<TransferDone> {
    let mut got = None;
    let done = device::wait_until(timeout_us, || {
        let Ok(handle) = ctrl(ci) else {
            return false;
        };
        let mut guard = handle.lock();
        let c = &mut *guard;
        c.poll_events();
        if let Some(t) = c.last_transfer {
            if t.slot_id == slot_id && t.ep_id == ep_id {
                c.last_transfer = None;
                got = Some(t);
                return true;
            }
        }
        false
    });
    if done {
        got.ok_or(Error::internal("xhci: transfer event vanished"))
    } else {
        Err(Error::timeout("xhci: transfer timed out"))
    }
}

/// One control-IN transfer on the default control endpoint (EP0): Setup
/// Stage (IDT, TRT = IN data), Data Stage (IN, `len` bytes into the device
/// scratch buffer) and Status Stage (OUT, IOC). Returns the number of bytes
/// actually received (requested length minus the event's residual).
pub(super) fn control_in(
    ci: usize,
    slot_id: u8,
    setup: [u8; 8],
    buf: &mut [u8],
    timeout_us: u64,
) -> Result<usize> {
    let len = buf.len();
    if len == 0 || len > 4096 {
        return Err(Error::invalid("xhci: control transfer length out of range"));
    }
    let setup_d0 = u32::from_le_bytes([setup[0], setup[1], setup[2], setup[3]]);
    let setup_d1 = u32::from_le_bytes([setup[4], setup[5], setup[6], setup[7]]);
    {
        let handle = ctrl(ci)?;
        let mut guard = handle.lock();
        let c = &mut *guard;
        let db = c.db;
        let dev = c
            .devices
            .iter_mut()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::missing("xhci: no such USB slot"))?;
        let scratch_phys = dev.scratch.phys();
        dev.ep0.push(
            setup_d0,
            setup_d1,
            8,
            (TRB_SETUP << TRB_TYPE_SHIFT) | TRB_IDT | TRT_IN_DATA,
        );
        dev.ep0.push(
            scratch_phys as u32,
            (scratch_phys >> 32) as u32,
            len as u32,
            (TRB_DATA << TRB_TYPE_SHIFT) | TRB_DIR_IN,
        );
        dev.ep0
            .push(0, 0, 0, (TRB_STATUS << TRB_TYPE_SHIFT) | TRB_IOC);
        c.last_transfer = None;
        // Make the new TRBs visible before ringing the device doorbell.
        core::sync::atomic::fence(Ordering::SeqCst);
        write32(db, slot_id as u64 * 4, EP0_DCI as u32);
    }
    let ev = wait_transfer(ci, slot_id, EP0_DCI, timeout_us)?;
    if ev.code != COMPLETION_SUCCESS && ev.code != COMPLETION_SHORT_PACKET {
        return Err(completion_error(ev.code));
    }
    let actual = len.saturating_sub(ev.residual as usize).min(len);
    if actual > 0 {
        let handle = ctrl(ci)?;
        let guard = handle.lock();
        let c = &*guard;
        let dev = c
            .devices
            .iter()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::internal("xhci: device vanished"))?;
        // SAFETY: `scratch` owns one page; `actual <= len <= 4096`.
        unsafe {
            core::ptr::copy_nonoverlapping(dev.scratch.virt_ptr(), buf.as_mut_ptr(), actual);
        }
    }
    Ok(actual)
}

/// One control transfer without a data stage on EP0: Setup Stage (IDT, TRT =
/// no data) + Status Stage (IN, IOC). Used for SET_CONFIGURATION and the HID
/// class requests (SET_IDLE / SET_PROTOCOL).
pub(super) fn control_no_data(
    ci: usize,
    slot_id: u8,
    setup: [u8; 8],
    timeout_us: u64,
) -> Result<()> {
    let setup_d0 = u32::from_le_bytes([setup[0], setup[1], setup[2], setup[3]]);
    let setup_d1 = u32::from_le_bytes([setup[4], setup[5], setup[6], setup[7]]);
    {
        let handle = ctrl(ci)?;
        let mut guard = handle.lock();
        let c = &mut *guard;
        let db = c.db;
        let dev = c
            .devices
            .iter_mut()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::missing("xhci: no such USB slot"))?;
        dev.ep0.push(
            setup_d0,
            setup_d1,
            8,
            (TRB_SETUP << TRB_TYPE_SHIFT) | TRB_IDT,
        );
        // No data stage: the status stage is IN (device acknowledges with ZLP).
        dev.ep0.push(
            0,
            0,
            0,
            (TRB_STATUS << TRB_TYPE_SHIFT) | TRB_IOC | TRB_DIR_IN,
        );
        c.last_transfer = None;
        core::sync::atomic::fence(Ordering::SeqCst);
        write32(db, slot_id as u64 * 4, EP0_DCI as u32);
    }
    let ev = wait_transfer(ci, slot_id, EP0_DCI, timeout_us)?;
    if ev.code != COMPLETION_SUCCESS && ev.code != COMPLETION_SHORT_PACKET {
        return Err(completion_error(ev.code));
    }
    Ok(())
}

/// Standard SET_CONFIGURATION request (host-to-device, recipient device).
pub(super) fn set_configuration_setup(config_value: u8) -> [u8; 8] {
    [0x00, USB_REQ_SET_CONFIGURATION, config_value, 0, 0, 0, 0, 0]
}

/// HID class request to an interface with no data stage and a `wValue`
/// argument (SET_IDLE value 0 = indefinite; SET_PROTOCOL value 0 = boot
/// protocol, 1 = report protocol).
pub(super) fn hid_class_setup_value(request: u8, value: u16, interface: u8) -> [u8; 8] {
    [
        0x21,
        request,
        value as u8,
        (value >> 8) as u8,
        interface,
        0,
        0,
        0,
    ]
}

/// HID class request with `wValue` 0 (see `hid_class_setup_value`).
pub(super) fn hid_class_setup(request: u8, interface: u8) -> [u8; 8] {
    hid_class_setup_value(request, 0, interface)
}

/// Standard GET_DESCRIPTOR setup packet (device-to-host, recipient device).
pub(super) fn get_descriptor_setup(desc_type: u8, index: u8, langid: u16, length: u16) -> [u8; 8] {
    let wvalue = ((desc_type as u16) << 8) | index as u16;
    [
        0x80,
        0x06,
        wvalue as u8,
        (wvalue >> 8) as u8,
        langid as u8,
        (langid >> 8) as u8,
        length as u8,
        (length >> 8) as u8,
    ]
}

pub(super) fn enable_slot(ci: usize) -> Result<u8> {
    let comp = send_command(ci, 0, 0, 0, 0, TRB_ENABLE_SLOT, 1_000_000)?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Enable Slot command failed"));
    }
    if comp.slot_id == 0 {
        return Err(Error::hardware("xhci: Enable Slot returned slot 0"));
    }
    Ok(comp.slot_id as u8)
}

/// Slot Context dwords for a device at `path` (xHCI spec 6.2.2, same field
/// layout as Linux's `struct xhci_slot_ctx`):
/// - dword0: Route String[19:0] | Speed[23:20] | MTT[25] | Hub[26] |
///   Context Entries[31:27],
/// - dword1: Root Hub Port Number[23:16] | Number of Ports[31:24] (hubs),
/// - dword2: TT Hub Slot ID[7:0] | TT Port Number[15:8] (full/low-speed
///   device behind a high-speed hub; the controller then does the split
///   transactions itself).
///
/// Pure so the selftest can check the field packing without a controller.
pub(super) fn slot_dwords(
    path: &DevPath,
    speed: u32,
    is_hub: bool,
    hub_ports: u8,
    context_entries: u8,
) -> [u32; 4] {
    let mut d0 =
        (path.route & 0xF_FFFF) | ((speed & 0xF) << 20) | (((context_entries as u32) & 0x1F) << 27);
    let behind_hub_tt = path.hub_slot != 0 && path.parent_hs && speed <= 2;
    if behind_hub_tt && path.multi_tt {
        d0 |= 1 << 25; // MTT: connected through a high-speed multi-TT hub
    }
    if is_hub {
        d0 |= 1 << 26; // Hub: the slot is a hub (Number of Ports is valid)
    }
    let mut d1 = ((path.root_port as u32) & 0xFF) << 16;
    if is_hub {
        d1 |= ((hub_ports as u32) & 0xFF) << 24;
    }
    let d2 = if behind_hub_tt {
        (path.hub_slot as u32) | ((path.hub_port as u32) << 8)
    } else {
        0
    };
    [d0, d1, d2, 0]
}

/// Fill an Input Context for Address Device / Evaluate Context: Input
/// Control Context adds Slot + EP0, Slot Context carries route/speed/root
/// port/TT/context entries, EP0 Context is the control endpoint with its ring.
pub(super) fn write_input_context(
    buf: &DmaBuffer,
    ctx_size: usize,
    path: &DevPath,
    speed: u32,
    mps: u16,
    ring_phys: u64,
) {
    let va = buf.virt_ptr() as u64;
    // Input Control Context: Drop = 0, Add = Slot Context + EP0 Context.
    write32(va, 0x00, 0);
    write32(va, 0x04, (1 << CTX_SLOT) | (1 << CTX_EP0));
    // Slot Context: route string, speed, context entries = 1 (EP0 only),
    // root hub port number (1-based), TT info when behind a high-speed hub.
    let s = ((1 + CTX_SLOT) * ctx_size) as u64;
    let d = slot_dwords(path, speed, false, 0, 1);
    for (i, w) in d.iter().enumerate() {
        write32(va, s + (i as u64) * 4, *w);
    }
    // Default control endpoint context.
    let e = ((1 + CTX_EP0) * ctx_size) as u64;
    write32(va, e, 0);
    write32(va, e + 0x04, (EP_TYPE_CONTROL << 3) | ((mps as u32) << 16));
    write32(va, e + 0x08, ((ring_phys as u32) & !0xF) | 1); // deq + DCS=1
    write32(va, e + 0x0C, (ring_phys >> 32) as u32);
    write32(va, e + 0x10, 8); // average TRB length
}

/// Endpoint Context Interval field: the controller services the endpoint
/// every 2^field * 125 µs. High/Super speed bInterval already encodes the
/// period as 2^(bInterval-1) microframes, so the field is `bInterval - 1`.
/// Full/Low speed bInterval is in 1 ms frames (8 microframes each), rounded
/// down to a power of two. (QEMU's hcd-xhci reads the field as this exponent:
/// `interval = 1 << field`.)
pub(super) fn interval_exponent(speed: u32, b_interval: u8) -> u8 {
    match speed {
        3..=5 => b_interval.clamp(1, 16) - 1,
        _ => {
            let microframes = (b_interval.max(1) as u32) * 8;
            let exponent = 31 - microframes.leading_zeros();
            exponent.clamp(3, 10) as u8
        }
    }
}

/// Fill an Input Context for Configure Endpoint: Add Slot + the Interrupt IN
/// endpoint context at index `ep_dci`; the Slot Context keeps the device's
/// topology (route/TT/root port, hub bits) and raises Context Entries to the
/// highest DCI.
// Context fields are passed flat to mirror the xHCI input-context layout.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_ep_input_context(
    buf: &DmaBuffer,
    ctx_size: usize,
    path: &DevPath,
    speed: u32,
    is_hub: bool,
    hub_ports: u8,
    info: &HidInterface,
    ring_phys: u64,
    interval: u8,
    context_entries: u8,
) {
    let va = buf.virt_ptr() as u64;
    // Input Control Context: Drop = none, Add = Slot Context + endpoint.
    write32(va, 0x00, 0);
    write32(va, 0x04, (1 << CTX_SLOT) | (1 << info.ep_dci));
    // Slot Context: route, speed, Context Entries = highest DCI of every
    // endpoint that should exist on this device (a composite device with two
    // HID interfaces keeps both endpoint contexts), root port, TT/hub bits.
    let s = ((1 + CTX_SLOT) * ctx_size) as u64;
    let d = slot_dwords(path, speed, is_hub, hub_ports, context_entries);
    for (i, w) in d.iter().enumerate() {
        write32(va, s + (i as u64) * 4, *w);
    }
    // Endpoint Context (index = DCI): Interval exponent, CErr=3, EP type
    // Interrupt IN, max packet size, ring dequeue pointer with DCS=1, average
    // TRB length.
    let e = ((1 + info.ep_dci as usize) * ctx_size) as u64;
    write32(va, e, (interval as u32) << 16);
    write32(
        va,
        e + 0x04,
        (3 << 1) | (EP_TYPE_INTERRUPT_IN << 3) | ((info.mps as u32) << 16),
    );
    write32(va, e + 0x08, ((ring_phys as u32) & !0xF) | 1);
    write32(va, e + 0x0C, (ring_phys >> 32) as u32);
    write32(va, e + 0x10, info.mps as u32);
}

/// Add one HID interrupt-IN endpoint context to its slot (Configure Endpoint
/// command, type 12).
pub(super) fn configure_endpoint(
    ci: usize,
    slot_id: u8,
    info: &HidInterface,
    ring_phys: u64,
) -> Result<()> {
    let phys = {
        let handle = ctrl(ci)?;
        let mut guard = handle.lock();
        let c = &mut *guard;
        let ctx_size = c.ctx_size;
        let dev = c
            .devices
            .iter_mut()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::missing("xhci: no such USB slot"))?;
        dev.in_ctx.zero();
        let interval = interval_exponent(dev.speed, info.interval);
        // Keep the slot's Context Entries at the highest DCI across all HID
        // endpoints already configured for this device (composite devices
        // expose several interfaces; a later interface with a lower DCI must
        // not truncate the endpoint context set).
        let existing_max = c
            .endpoints
            .iter()
            .filter(|e| e.ctrl == ci && e.slot_id == slot_id)
            .map(|e| e.ep_dci)
            .max()
            .unwrap_or(0);
        let context_entries = existing_max.max(info.ep_dci);
        write_ep_input_context(
            &dev.in_ctx,
            ctx_size,
            &dev.path,
            dev.speed,
            dev.is_hub,
            dev.hub_ports,
            info,
            ring_phys,
            interval,
            context_entries,
        );
        core::sync::atomic::fence(Ordering::SeqCst);
        dev.in_ctx.phys()
    };
    let comp = send_command(
        ci,
        slot_id,
        phys as u32,
        (phys >> 32) as u32,
        0,
        TRB_CONFIGURE_ENDPOINT,
        1_000_000,
    )?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Configure Endpoint command failed"));
    }
    Ok(())
}

/// Enable a slot, allocate its contexts + EP0 ring and issue Address Device.
pub(super) fn address_device(ci: usize, path: DevPath, speed: u32) -> Result<UsbDevice> {
    let slot_id = enable_slot(ci)?;
    let dev_ctx = DmaBuffer::alloc(1)?;
    dev_ctx.zero();
    let in_ctx = DmaBuffer::alloc(1)?;
    in_ctx.zero();
    let ep0 = TrbRing::new(RING_TRBS - 1)?;
    let scratch = DmaBuffer::alloc(1)?;
    scratch.zero();
    let mps = ep0_mps_for_speed(speed);
    let ctx_size = {
        let handle = ctrl(ci)?;
        let guard = handle.lock();
        let c = &*guard;
        if slot_id as usize > c.max_slots {
            return Err(Error::hardware(
                "xhci: Enable Slot returned slot beyond MaxSlots",
            ));
        }
        // DCBAA[slot] = device context physical address (software writes it
        // before Address Device).
        // SAFETY: DCBAA has (MaxSlots + 1) 8-byte entries and slot <= MaxSlots.
        unsafe {
            core::ptr::write_volatile(
                (c.dcbaa.virt_ptr() as *mut u64).add(slot_id as usize),
                dev_ctx.phys(),
            );
        }
        core::sync::atomic::fence(Ordering::SeqCst);
        c.ctx_size
    };
    write_input_context(&in_ctx, ctx_size, &path, speed, mps, ep0.phys);
    core::sync::atomic::fence(Ordering::SeqCst);
    let comp = send_command(
        ci,
        slot_id,
        in_ctx.phys() as u32,
        (in_ctx.phys() >> 32) as u32,
        0,
        TRB_ADDRESS_DEVICE,
        1_000_000,
    )?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Address Device command failed"));
    }
    Ok(UsbDevice {
        slot_id,
        path,
        speed,
        is_hub: false,
        hub_ports: 0,
        _dev_ctx: dev_ctx,
        in_ctx,
        ep0,
        ep0_mps: mps,
        scratch,
        configured: false,
        #[cfg(feature = "selftest")]
        vendor: 0,
        #[cfg(feature = "selftest")]
        product: 0,
        #[cfg(feature = "selftest")]
        dev_class: 0,
        #[cfg(feature = "selftest")]
        dev_subclass: 0,
        #[cfg(feature = "selftest")]
        dev_protocol: 0,
        #[cfg(feature = "selftest")]
        manufacturer: String::new(),
        #[cfg(feature = "selftest")]
        product_name: String::new(),
        #[cfg(feature = "selftest")]
        cfg_desc: Vec::new(),
    })
}

/// Read a USB string descriptor (index from the device descriptor, language
/// ID 0x0409) and approximate it as ASCII for diagnostics. Returns an empty
/// string when the descriptor is absent or the transfer fails.
pub(super) fn read_usb_string(ci: usize, slot_id: u8, index: u8) -> String {
    let mut out = String::new();
    if index == 0 {
        return out;
    }
    let mut buf = [0u8; 128];
    let setup = [
        0x80,
        0x06,
        index,
        0x03,
        0x09,
        0x04,
        buf.len() as u8,
        (buf.len() >> 8) as u8,
    ];
    let Ok(n) = control_in(ci, slot_id, setup, &mut buf, 200_000) else {
        return out;
    };
    if n < 4 || buf[1] != 0x03 {
        return out;
    }
    let mut i = 2usize;
    while i + 1 < n && buf[i] != 0 {
        let ch = u16::from_le_bytes([buf[i], buf[i + 1]]);
        if ch < 0x80 {
            out.push(ch as u8 as char);
        } else {
            out.push('?');
        }
        i += 2;
    }
    out
}

/// Update the EP0 max packet size through Evaluate Context (used for
/// full-speed devices whose bMaxPacketSize0 is larger than the initial 8).
pub(super) fn update_ep0_mps(ci: usize, slot_id: u8, mps: u16) -> Result<()> {
    let phys = {
        let handle = ctrl(ci)?;
        let mut guard = handle.lock();
        let c = &mut *guard;
        let ctx_size = c.ctx_size;
        let dev = c
            .devices
            .iter_mut()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::missing("xhci: no such USB slot"))?;
        write_input_context(
            &dev.in_ctx,
            ctx_size,
            &dev.path,
            dev.speed,
            mps,
            dev.ep0.phys,
        );
        core::sync::atomic::fence(Ordering::SeqCst);
        dev.ep0_mps = mps;
        dev.in_ctx.phys()
    };
    let comp = send_command(
        ci,
        slot_id,
        phys as u32,
        (phys >> 32) as u32,
        0,
        TRB_EVAL_CONTEXT,
        1_000_000,
    )?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Evaluate Context command failed"));
    }
    Ok(())
}
