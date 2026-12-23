//! USB port and device enumeration: port reset, Address Device, device and
//! configuration descriptors, and configuration parsing.

use super::*;

/// Position of a USB device in the xHCI topology. A device on a root port has
/// `route == 0`, `hub_slot == 0` and `level == 1`. A device behind a hub
/// carries the xHCI Route String (4 bits per hub tier, tier 1 = port on the
/// first hub), the slot/port of its parent hub (also the Transaction
/// Translator for a full/low-speed device behind a high-speed hub) and the
/// root port at the top of the chain (Slot Context Root Hub Port Number).
#[derive(Clone, Copy, Default)]
pub(super) struct DevPath {
    /// 1-based root hub port number of the top device in this chain.
    pub(super) root_port: u8,
    /// xHCI Route String: nibble N = port number on the hub at tier N+1.
    pub(super) route: u32,
    /// Slot ID of the parent hub (0 = attached directly to a root port).
    pub(super) hub_slot: u8,
    /// Downstream port number on the parent hub (0 = root port).
    pub(super) hub_port: u8,
    /// Parent hub runs at high speed, so the child uses the hub's Transaction
    /// Translator (TT Hub Slot ID / TT Port Number in the Slot Context).
    pub(super) parent_hs: bool,
    /// Parent hub is a high-speed multi-TT hub (protocol 2).
    pub(super) multi_tt: bool,
    /// Topology level: 1 = root port device, 2 = behind a hub on a root port.
    pub(super) level: u8,
}

impl DevPath {
    /// A device attached directly to root port `port` (1-based).
    pub(super) fn root(port: u8) -> Self {
        DevPath {
            root_port: port,
            route: 0,
            hub_slot: 0,
            hub_port: 0,
            parent_hs: false,
            multi_tt: false,
            level: 1,
        }
    }

    /// Path of a device on downstream port `port` of the hub `self` whose
    /// slot ID is `hub_slot` (Linux: `route = parent->route + port << 4 *
    /// (parent->level - 1)`). `parent_hs` is true when the hub is a
    /// high-speed hub (its TT handles the child's split transactions).
    pub(super) fn child(&self, hub_slot: u8, port: u8, parent_hs: bool, multi_tt: bool) -> Self {
        let shift = 4 * self.level.saturating_sub(1) as u32;
        DevPath {
            root_port: self.root_port,
            route: self.route | (((port as u32) & 0xF) << shift),
            hub_slot,
            hub_port: port,
            parent_hs,
            multi_tt,
            level: self.level.saturating_add(1),
        }
    }
}

/// One enumerated USB device on an xHCI slot. The DMA buffers stay alive as
/// long as the device is registered in `Controller::devices`.
pub(super) struct UsbDevice {
    pub(super) slot_id: u8,
    /// Topology position: root port, route string and (behind a hub) the
    /// parent hub slot/port used for the Transaction Translator.
    pub(super) path: DevPath,
    /// PORTSC speed code (1 full, 2 low, 3 high, 4 super, 5 super+).
    pub(super) speed: u32,
    /// Hub-class device (class 0x09); `hub_ports` is bNbrPorts once the hub
    /// descriptor has been read (Slot Context Hub bit + Number of Ports).
    pub(super) is_hub: bool,
    pub(super) hub_ports: u8,
    /// Device Context (Slot + 31 Endpoint Contexts), pointed to by DCBAA.
    pub(super) _dev_ctx: DmaBuffer,
    /// Input Context scratch for Address Device / Evaluate Context /
    /// Configure Endpoint.
    pub(super) in_ctx: DmaBuffer,
    /// Default control endpoint ring (DCI 1).
    pub(super) ep0: TrbRing,
    pub(super) ep0_mps: u16,
    /// Data stage scratch for control transfers (one page).
    pub(super) scratch: DmaBuffer,
    /// SET_CONFIGURATION has been sent (once per device).
    pub(super) configured: bool,
    /// Identity + raw configuration descriptor, kept for the boot-screen
    /// diagnostics (`xhci::dump_input`, selftest builds only): lets the
    /// console show every interface/endpoint the device exposes, not just the
    /// HID ones we use.
    #[cfg(feature = "selftest")]
    pub(super) vendor: u16,
    #[cfg(feature = "selftest")]
    pub(super) product: u16,
    #[cfg(feature = "selftest")]
    pub(super) dev_class: u8,
    #[cfg(feature = "selftest")]
    pub(super) dev_subclass: u8,
    #[cfg(feature = "selftest")]
    pub(super) dev_protocol: u8,
    /// USB string descriptors (iManufacturer / iProduct), ASCII-approximated
    /// for the boot-screen device list (e.g. "MCHOSE 2.4G Wireless").
    #[cfg(feature = "selftest")]
    pub(super) manufacturer: String,
    #[cfg(feature = "selftest")]
    pub(super) product_name: String,
    #[cfg(feature = "selftest")]
    pub(super) cfg_desc: Vec<u8>,
}

/// Reset every connected port and enumerate the devices on it. Returns
/// (devices, HID interfaces, boot keyboards, boot mice, kbd ep/mps, mouse
/// ep/mps). Failures on one port are logged and do not stop the others.
pub(super) fn enumerate_ports(ci: usize) -> (usize, usize, usize, usize, u8, u16, u8, u16) {
    let (op, max_ports) = match ctrl(ci) {
        Ok(handle) => {
            let guard = handle.lock();
            (guard.op, guard.max_ports)
        }
        Err(_) => return (0, 0, 0, 0, 0, 0, 0, 0),
    };
    let mut devices = 0usize;
    let mut usable: Vec<HidInterface> = Vec::new();

    for port in 0..max_ports {
        let port_num = port + 1;
        let off = OP_PORTSC + (port as u64) * 0x10;
        if read32(op, off) & PORTSC_CCS == 0 {
            continue;
        }
        // Port reset: PR is RW1S and self-clears when reset completes.
        write32(op, off, PORTSC_PP | PORTSC_CHANGE_BITS | PORTSC_PR);
        if !device::wait_until(500_000, || read32(op, off) & PORTSC_PR == 0) {
            kprintln!("[xhci] port {} reset timeout", port_num);
            continue;
        }
        // Wait for the port to be enabled and the speed to settle. VMware's
        // virtual USB mouse only comes up after a real PR write and may take
        // longer than a few milliseconds to finish link training.
        // Best effort: the caller checks PED/speed after the wait.
        let _ = device::wait_until(200_000, || {
            let sc = read32(op, off);
            sc & PORTSC_PED != 0 && (sc >> PORTSC_SPEED_SHIFT) & 0xF != 0
        });
        let sc = read32(op, off);
        let speed = (sc >> PORTSC_SPEED_SHIFT) & 0xF;
        let pls = (sc >> PORTSC_PLS_SHIFT) & 0xF;
        // Clear the change bits left by connect/reset.
        write32(op, off, PORTSC_PP | PORTSC_CHANGE_BITS);
        kprintln!("[xhci] port {} connect ({})", port_num, speed_name(speed));
        if speed == 0 || sc & PORTSC_PED == 0 {
            kprintln!(
                "[xhci] port {} reset failed (no speed, pls {}, portsc {:#010x})",
                port_num,
                pls,
                sc
            );
            continue;
        }
        match enumerate_device(ci, DevPath::root(port_num as u8), speed) {
            Ok(out) => {
                devices += out.devices;
                usable.extend(out.hids);
            }
            Err(e) => {
                kprintln!("[xhci] port {} enumerate failed: {}", port_num, e);
            }
        }
    }
    let mut hid = 0usize;
    let mut kbd = 0usize;
    let mut mouse = 0usize;
    let mut kbd_ep = 0u8;
    let mut kbd_mps = 0u16;
    let mut mouse_ep = 0u8;
    let mut mouse_mps = 0u16;
    for h in usable.iter() {
        hid += 1;
        if h.kbd {
            kbd += 1;
            if kbd_ep == 0 {
                kbd_ep = h.ep_addr;
                kbd_mps = h.mps;
            }
        }
        if h.mouse {
            mouse += 1;
            if mouse_ep == 0 {
                mouse_ep = h.ep_addr;
                mouse_mps = h.mps;
            }
        }
    }
    kprintln!(
        "[usb] enumerated {} device(s), {} HID boot interface(s) ({} keyboard, {} mouse)",
        devices,
        hid,
        kbd,
        mouse
    );
    (devices, hid, kbd, mouse, kbd_ep, kbd_mps, mouse_ep, mouse_mps)
}

/// Parse a configuration descriptor blob and collect boot HID interfaces
/// (class 0x03, boot subclass, protocol keyboard 1 / mouse 2) with their
/// first Interrupt IN endpoint.
pub(super) fn parse_config(slot_id: u8, buf: &[u8]) -> Vec<HidInterface> {
    let mut hids = Vec::new();
    let mut config_value = 0u8;
    // Interface currently open: (number, boot protocol or 0, generic flag,
    // report descriptor length from the HID descriptor).
    let mut current: Option<(u8, u8, bool, u16)> = None;
    let mut off = 0usize;
    while off + 2 <= buf.len() {
        let blen = buf[off] as usize;
        let btype = buf[off + 1];
        if blen < 2 || off + blen > buf.len() {
            break;
        }
        match btype {
            DESC_CONFIG => {
                if blen >= 9 {
                    config_value = buf[off + 5];
                }
            }
            DESC_INTERFACE => {
                if blen >= 9 {
                    let iface = buf[off + 2];
                    let class = buf[off + 5];
                    let subclass = buf[off + 6];
                    let protocol = buf[off + 7];
                    let boot = class == HID_CLASS
                        && subclass == HID_SUBCLASS_BOOT
                        && (protocol == HID_PROTOCOL_KEYBOARD
                            || protocol == HID_PROTOCOL_MOUSE);
                    current = if boot {
                        Some((iface, protocol, false, 0))
                    } else if class == HID_CLASS {
                        // Generic HID (subclass 0): layout comes from its
                        // report descriptor (e.g. VMware's virtual mouse).
                        Some((iface, 0, true, 0))
                    } else {
                        None
                    };
                }
            }
            DESC_HID => {
                if blen >= 9 {
                    if let Some(cur) = current.as_mut() {
                        cur.3 = (buf[off + 7] as u16) | ((buf[off + 8] as u16) << 8);
                    }
                }
            }
            DESC_ENDPOINT if blen >= 7 => {
                if let Some((iface, protocol, generic, report_len)) = current {
                        let addr = buf[off + 2];
                        let attr = buf[off + 3];
                        let mps =
                            ((buf[off + 4] as u16) | ((buf[off + 5] as u16) << 8)) & 0x07FF;
                        let interval = buf[off + 6];
                        if addr & 0x80 != 0 && attr & 0x03 == 0x03 {
                            let ep_num = addr & 0x0F;
                            let (kbd, mouse) = if generic {
                                (false, false)
                            } else {
                                (
                                    protocol == HID_PROTOCOL_KEYBOARD,
                                    protocol == HID_PROTOCOL_MOUSE,
                                )
                            };
                            hids.push(HidInterface {
                                slot_id,
                                config_value,
                                interface: iface,
                                protocol,
                                generic,
                                kbd,
                                mouse,
                                ep_addr: addr,
                                ep_dci: ep_num * 2 + 1,
                                mps,
                                interval,
                                report_len,
                            });
                            // Keep `current` open: a HID interface may declare
                            // more than one Interrupt IN endpoint (composite
                            // keyboard+mouse interfaces on gaming devices put
                            // the keyboard and pointer collections on separate
                            // endpoints). Every one of them is configured.
                        }
                }
            }
            _ => {}
        }
        off += blen;
    }
    hids
}

/// What one `enumerate_device` call found: the number of USB devices
/// addressed (the device itself plus anything behind it if it is a hub), the
/// slot of the first device, and the usable HID interfaces to bring up.
pub(super) struct EnumOutcome {
    #[cfg(feature = "selftest")]
    pub(super) slot: u8,
    pub(super) devices: usize,
    pub(super) hids: Vec<HidInterface>,
}

/// True when the configuration descriptor contains a hub-class interface
/// (hubs normally declare class 0x09 at device level too).
pub(super) fn cfg_has_hub_interface(buf: &[u8]) -> bool {
    let mut off = 0usize;
    while off + 2 <= buf.len() {
        let blen = buf[off] as usize;
        let btype = buf[off + 1];
        if blen < 2 || off + blen > buf.len() {
            break;
        }
        if btype == DESC_INTERFACE && blen >= 9 && buf[off + 5] == HUB_CLASS {
            return true;
        }
        off += blen;
    }
    false
}

/// Enumerate one connected port: Address Device, read the device descriptor
/// (8 -> 18 bytes), read the configuration descriptor (9 -> wTotalLength)
/// and parse HID boot interfaces. Hubs are configured and their downstream
/// ports enumerated recursively. Logs `[usb] dev ...` and `[usb] HID ...`.
pub(super) fn enumerate_device(ci: usize, path: DevPath, speed: u32) -> Result<EnumOutcome> {
    let dev = address_device(ci, path, speed)?;
    let slot_id = dev.slot_id;
    {
        let handle = ctrl(ci)?;
        let mut guard = handle.lock();
        let c = &mut *guard;
        c.devices.push(dev);
    }

    // Device descriptor: 8 bytes first (works with any EP0 max packet), then
    // the full 18-byte descriptor.
    let mut head = [0u8; 8];
    let n = control_in(
        ci,
        slot_id,
        get_descriptor_setup(DESC_DEVICE, 0, 0, 8),
        &mut head,
        500_000,
    )?;
    if n < 8 || head[1] != DESC_DEVICE {
        return Err(Error::corrupt("xhci: bad device descriptor header"));
    }
    let mps0 = head[7];
    let cur_mps = match ctrl(ci) {
        Ok(handle) => {
            let guard = handle.lock();
            guard
                .devices
                .iter()
                .find(|d| d.slot_id == slot_id)
                .map(|d| d.ep0_mps)
                .unwrap_or(0)
        }
        Err(_) => 0,
    };
    if speed == 1 && mps0 != 0 && mps0 as u16 != cur_mps {
        update_ep0_mps(ci, slot_id, mps0 as u16)?;
    }
    let mut desc = [0u8; 18];
    let n = control_in(
        ci,
        slot_id,
        get_descriptor_setup(DESC_DEVICE, 0, 0, 18),
        &mut desc,
        500_000,
    )?;
    if n < 18 || desc[0] < 18 || desc[1] != DESC_DEVICE {
        return Err(Error::corrupt("xhci: short device descriptor"));
    }
    let vendor = u16::from_le_bytes([desc[8], desc[9]]);
    let product = u16::from_le_bytes([desc[10], desc[11]]);
    let bcd_usb = u16::from_le_bytes([desc[2], desc[3]]);
    #[cfg(feature = "selftest")]
    let manufacturer = read_usb_string(ci, slot_id, desc[14]);
    let product_name = read_usb_string(ci, slot_id, desc[15]);
    kprintln!(
        "[usb] dev {} {:04x}:{:04x} bcdUSB {:#06x} class {:02x}:{:02x}:{:02x} mps0 {} \"{}\"",
        slot_id,
        vendor,
        product,
        bcd_usb,
        desc[4],
        desc[5],
        desc[6],
        desc[7],
        product_name
    );

    // Configuration descriptor: 9-byte header, then wTotalLength bytes.
    let mut header = [0u8; 9];
    let n = control_in(
        ci,
        slot_id,
        get_descriptor_setup(DESC_CONFIG, 0, 0, 9),
        &mut header,
        500_000,
    )?;
    if n < 9 || header[1] != DESC_CONFIG {
        return Err(Error::corrupt("xhci: bad configuration descriptor"));
    }
    let total = (header[2] as usize) | ((header[3] as usize) << 8);
    let want = total.min(CONFIG_BUF_MAX);
    if want < 9 {
        return Err(Error::corrupt("xhci: configuration descriptor too short"));
    }
    let mut cfg = [0u8; CONFIG_BUF_MAX];
    let n = control_in(
        ci,
        slot_id,
        get_descriptor_setup(DESC_CONFIG, 0, 0, want as u16),
        &mut cfg[..want],
        500_000,
    )?;
    if n < 9 {
        return Err(Error::corrupt("xhci: short configuration descriptor"));
    }
    #[cfg(feature = "selftest")]
    {
        if let Ok(handle) = ctrl(ci) {
            let mut guard = handle.lock();
            if let Some(d) = guard.devices.iter_mut().find(|d| d.slot_id == slot_id) {
                d.vendor = vendor;
                d.product = product;
                d.dev_class = desc[4];
                d.dev_subclass = desc[5];
                d.dev_protocol = desc[6];
                d.manufacturer = manufacturer.clone();
                d.product_name = product_name.clone();
                d.cfg_desc.clear();
                d.cfg_desc.extend_from_slice(&cfg[..n]);
            }
        }
    }
    // Hub-class device: configure it and enumerate the devices on its
    // downstream ports (the HID loop below does not apply to hubs).
    if desc[4] == HUB_CLASS || cfg_has_hub_interface(&cfg[..n]) {
        return enumerate_hub(ci, slot_id, path, speed, desc[6], &cfg[..n]);
    }
    let hids = parse_config(slot_id, &cfg[..n]);
    let mut usable = Vec::new();
    for h in &hids {
        let mut info = *h;
        // Fetch and parse the report descriptor. Generic interfaces need it
        // to know what they are; boot interfaces are checked too because a
        // boot keyboard may carry an extra pointer collection (macro/mouse
        // keys under a second report ID) that only report protocol exposes.
        let mut map: Option<HidReportMap> = None;
        let mut rb = [0u8; REPORT_DESC_MAX];
        let mut rb_len = 0usize;
        #[cfg(feature = "selftest")]
        let mut skip_reason: Option<String> = None;
        if info.report_len != 0 {
            let want = (info.report_len as usize).min(REPORT_DESC_MAX);
            let setup = [
                0x81,
                0x06,
                0x00,
                DESC_REPORT,
                info.interface,
                0x00,
                (info.report_len & 0xFF) as u8,
                (info.report_len >> 8) as u8,
            ];
            match control_in(ci, slot_id, setup, &mut rb[..want], 500_000) {
                Ok(m) => {
                    rb_len = m;
                    if let Some(parsed) = HidReportMap::parse(&rb[..m]) {
                        if parsed.max_report_len() <= HID_REPORT_SLOT {
                            map = Some(parsed);
                        } else {
                            kprintln!(
                                "[usb] HID iface {} report map too large ({} bytes > {} byte slot)",
                                info.interface,
                                parsed.max_report_len(),
                                HID_REPORT_SLOT
                            );
                            #[cfg(feature = "selftest")]
                            {
                                let mut s = String::new();
                                let _ = write!(
                                    s,
                                    "report map too large ({} B > {} B slot)",
                                    parsed.max_report_len(),
                                    HID_REPORT_SLOT
                                );
                                skip_reason = Some(s);
                            }
                        }
                    } else {
                        #[cfg(feature = "selftest")]
                        {
                            skip_reason = Some(String::from(
                                "no keyboard/pointer collection in report descriptor",
                            ));
                        }
                    }
                }
                Err(e) => {
                    if info.generic {
                        kprintln!(
                            "[usb] HID generic iface {} report descriptor read failed: {}",
                            info.interface,
                            e
                        );
                    }
                    #[cfg(feature = "selftest")]
                    {
                        let mut s = String::new();
                        let _ = write!(s, "report descriptor read failed: {}", e);
                        skip_reason = Some(s);
                    }
                }
            }
        } else {
            #[cfg(feature = "selftest")]
            {
                skip_reason = Some(String::from("no report descriptor"));
            }
        }
        let report_desc: &[u8] = &rb[..rb_len];
        if info.generic {
            // Generic HID interface (subclass 0): keyboard, pointer or both,
            // decoded from its report descriptor (with or without report IDs).
            let Some(parsed) = map else {
                if info.report_len == 0 {
                    kprintln!(
                        "[usb] HID generic iface {} skipped (no report descriptor)",
                        info.interface
                    );
                } else {
                    kprintln!(
                        "[usb] HID generic iface {} ep {:#04x} skipped (no keyboard/pointer collection)",
                        info.interface,
                        info.ep_addr
                    );
                }
                #[cfg(feature = "selftest")]
                {
                    let reason = skip_reason
                        .clone()
                        .unwrap_or_else(|| String::from("no keyboard/pointer collection"));
                    record_skipped(ci, &info, report_desc, reason);
                }
                continue;
            };
            info.kbd = parsed.has_keyboard();
            info.mouse = parsed.has_pointer();
            info.protocol = if info.kbd {
                HID_PROTOCOL_KEYBOARD
            } else {
                HID_PROTOCOL_MOUSE
            };
            let mut first_ptr: Option<HidPointerLayout> = None;
            for i in 0..parsed.len() {
                if let Some(HidReportLayout::Pointer(p)) = parsed.get(i) {
                    first_ptr = Some(p);
                    break;
                }
            }
            if let Some(layout) = first_ptr {
                let kind = if layout.absolute {
                    "absolute"
                } else {
                    "relative"
                };
                kprintln!(
                    "[usb] HID generic pointer iface {} ep {:#04x} mps {} interval {} report {} bytes ({} buttons, {} X {} bits @{} {}..={}, Y {} bits @{} {}..={})",
                    info.interface,
                    info.ep_addr,
                    info.mps,
                    info.interval,
                    layout.report_len(),
                    layout.buttons_count,
                    kind,
                    layout.x_bits,
                    layout.x_bit,
                    layout.x_min,
                    layout.x_max,
                    layout.y_bits,
                    layout.y_bit,
                    layout.y_min,
                    layout.y_max
                );
            } else {
                kprintln!(
                    "[usb] HID generic keyboard iface {} ep {:#04x} mps {} interval {} report map {} byte(s)",
                    info.interface,
                    info.ep_addr,
                    info.mps,
                    info.interval,
                    parsed.max_report_len()
                );
            }
            if parsed.len() > 1 || parsed.uses_report_ids() {
                kprintln!(
                    "[usb] HID generic iface {} report map: {} report(s), report IDs {}, max {} byte(s)",
                    info.interface,
                    parsed.len(),
                    u8::from(parsed.uses_report_ids()),
                    parsed.max_report_len()
                );
            }
            match setup_hid_endpoint(
                ci,
                &info,
                HidSetup::Map {
                    map: Box::new(parsed),
                    boot_iface: false,
                },
                report_desc,
            ) {
                Ok(ep) => {
                    kprintln!(
                        "[usb] HID generic iface {} configured: ep {:#04x} dci {} mps {} interval {} trb len {} ({} TRBs armed)",
                        ep.interface,
                        ep.ep_addr,
                        ep.ep_dci,
                        ep.mps,
                        ep.interval,
                        ep.trb_len(),
                        HID_EP_TRBS
                    );
                    if let Ok(handle) = ctrl(ci) {
                        let mut guard = handle.lock();
                        guard.endpoints.push(ep);
                    }
                    usable.push(info);
                }
                Err(e) => {
                    kprintln!(
                        "[usb] HID generic iface {} setup failed: {}",
                        info.interface,
                        e
                    );
                    #[cfg(feature = "selftest")]
                    {
                        let mut s = String::new();
                        let _ = write!(s, "endpoint setup failed: {}", e);
                        record_skipped(ci, &info, report_desc, s);
                    }
                }
            }
            continue;
        }
        // Boot HID interface (keyboard / mouse). Two cases must use the report
        // protocol (SET_PROTOCOL wValue 1) and report-descriptor decoding
        // instead of the fixed boot report format:
        //  - a boot keyboard whose report descriptor also defines a pointer
        //    collection (gaming keyboard macro/mouse keys), so both work;
        //  - a boot mouse whose report descriptor declares report IDs. Such a
        //    device keeps sending report-protocol reports with an ID prefix
        //    even though it advertises the boot subclass (real-machine
        //    MCHOSE G3 V2 iface 0: report ID 2 = 16 buttons, 16-bit X/Y,
        //    wheel, pan). The 3-byte boot decoder would read the report ID as
        //    buttons and the button bits as X deltas, so clicks moved the
        //    pointer right while real motion decoded as no-event.
        if let Some(parsed) = map {
            let kbd_with_pointer = info.protocol == HID_PROTOCOL_KEYBOARD && parsed.has_pointer();
            let mouse_with_ids = info.protocol == HID_PROTOCOL_MOUSE
                && parsed.uses_report_ids()
                && parsed.has_pointer();
            if kbd_with_pointer || mouse_with_ids {
                info.kbd = parsed.has_keyboard();
                info.mouse = parsed.has_pointer();
                let label = if kbd_with_pointer {
                    kprintln!(
                        "[usb] HID boot keyboard iface {} ep {:#04x} also has pointer collection: report protocol ({} report(s), max {} byte(s))",
                        info.interface,
                        info.ep_addr,
                        parsed.len(),
                        parsed.max_report_len()
                    );
                    "keyboard+pointer"
                } else {
                    kprintln!(
                        "[usb] HID boot mouse iface {} ep {:#04x} uses report IDs: report protocol ({} report(s), max {} byte(s))",
                        info.interface,
                        info.ep_addr,
                        parsed.len(),
                        parsed.max_report_len()
                    );
                    "mouse (report map)"
                };
                match setup_hid_endpoint(
                    ci,
                    &info,
                    HidSetup::Map {
                        map: Box::new(parsed),
                        boot_iface: true,
                    },
                    report_desc,
                ) {
                    Ok(ep) => {
                        kprintln!(
                            "[usb] HID {} configured: iface {} ep {:#04x} dci {} mps {} interval {} trb len {} ({} TRBs armed)",
                            label,
                            ep.interface,
                            ep.ep_addr,
                            ep.ep_dci,
                            ep.mps,
                            ep.interval,
                            ep.trb_len(),
                            HID_EP_TRBS
                        );
                        if let Ok(handle) = ctrl(ci) {
                            let mut guard = handle.lock();
                            guard.endpoints.push(ep);
                        }
                        usable.push(info);
                    }
                    Err(e) => {
                        kprintln!(
                            "[usb] HID {} iface {} setup failed: {}",
                            label,
                            info.interface,
                            e
                        );
                        #[cfg(feature = "selftest")]
                        {
                            let mut s = String::new();
                            let _ = write!(s, "endpoint setup failed: {}", e);
                            record_skipped(ci, &info, report_desc, s);
                        }
                    }
                }
                continue;
            }
        }
        let kind = if info.protocol == HID_PROTOCOL_KEYBOARD {
            "keyboard"
        } else {
            "mouse"
        };
        kprintln!(
            "[usb] HID boot {} ep {:#04x} mps {} interval {}",
            kind,
            info.ep_addr,
            info.mps,
            info.interval
        );
        let setup = if info.protocol == HID_PROTOCOL_KEYBOARD {
            HidSetup::BootKeyboard
        } else {
            HidSetup::BootMouse
        };
        match setup_hid_endpoint(ci, &info, setup, report_desc) {
            Ok(ep) => {
                kprintln!(
                    "[usb] HID boot {} configured: iface {} ep {:#04x} dci {} mps {} interval {} ({} TRBs armed)",
                    kind,
                    ep.interface,
                    ep.ep_addr,
                    ep.ep_dci,
                    ep.mps,
                    ep.interval,
                    HID_EP_TRBS
                );
                if let Ok(handle) = ctrl(ci) {
                    let mut guard = handle.lock();
                    guard.endpoints.push(ep);
                }
                usable.push(info);
            }
            Err(e) => {
                kprintln!(
                    "[usb] HID boot {} iface {} setup failed: {}",
                    kind,
                    info.interface,
                    e
                );
                #[cfg(feature = "selftest")]
                {
                    let mut s = String::new();
                    let _ = write!(s, "endpoint setup failed: {}", e);
                    record_skipped(ci, &info, report_desc, s);
                }
            }
        }
    }
    Ok(EnumOutcome {
        #[cfg(feature = "selftest")]
        slot: slot_id,
        devices: 1,
        hids: usable,
    })
}
