//! USB HID interfaces: parsed `HidInterface` entries, boot/map decoders,
//! interrupt-IN endpoint setup, report decoding and endpoint recovery.

use super::*;

/// A HID interface found while parsing a configuration descriptor: either a
/// boot interface (stage 5c) or a generic HID interface whose report
/// descriptor is fetched (e.g. VMware's virtual USB mouse, subclass 0, or a
/// composite keyboard+mouse interface using report IDs).
#[derive(Clone, Copy)]
pub(super) struct HidInterface {
    pub(super) slot_id: u8,
    pub(super) config_value: u8,
    pub(super) interface: u8,
    /// HID protocol after classification: 1 = keyboard, 2 = mouse.
    pub(super) protocol: u8,
    /// True when the interface uses a report descriptor instead of the boot
    /// protocol (no SET_PROTOCOL(boot) request is sent).
    pub(super) generic: bool,
    /// Capabilities actually provided by the configured endpoint.
    pub(super) kbd: bool,
    pub(super) mouse: bool,
    /// Endpoint address (bit 7 = IN), e.g. 0x81.
    pub(super) ep_addr: u8,
    /// Endpoint context index (DCI): 2*ep_num + 1 for IN endpoints.
    pub(super) ep_dci: u8,
    pub(super) mps: u16,
    pub(super) interval: u8,
    /// HID report descriptor length from the HID descriptor.
    pub(super) report_len: u16,
}

/// Per-endpoint report decoder.
pub(super) enum HidDecoder {
    Keyboard(HidKeyboardDecoder),
    BootMouse(HidMouseDecoder),
    /// Report-map decoder for generic and composite interfaces (report IDs,
    /// keyboard + pointer collections on one interrupt-IN endpoint).
    Map(Box<HidMapDecoder>),
}

/// A configured HID interface (stage 5d): its interrupt-IN ring, report slots
/// and decoder state. Reports are decoded in `poll()` (thread context) and
/// pushed into the unified input ring as `Source::Usb` events.
pub(super) struct HidEndpoint {
    /// Controller slot (index into `SLOT_DEVICE`/ISR bases).
    pub(super) ctrl: usize,
    pub(super) slot_id: u8,
    pub(super) interface: u8,
    /// Capabilities provided by this endpoint (a composite keyboard+pointer
    /// endpoint sets both).
    pub(super) kbd: bool,
    pub(super) mouse: bool,
    pub(super) ep_addr: u8,
    pub(super) ep_dci: u8,
    pub(super) mps: u16,
    pub(super) interval: u8,
    /// Bytes requested per interrupt-IN TRB, sized so one complete report
    /// fits and a short/full packet ends the TRB.
    pub(super) trb_len: usize,
    /// Transfer ring: `HID_EP_TRBS` Normal TRBs + Link TRB.
    pub(super) ring: TrbRing,
    /// Report slots: `HID_EP_TRBS` slots of `HID_REPORT_SLOT` bytes each.
    pub(super) report_buf: DmaBuffer,
    pub(super) decoder: HidDecoder,
    /// Reports decoded from this endpoint (selftest builds only).
    #[cfg(feature = "selftest")]
    pub(super) report_count: u32,
    /// Pointer-collection reports seen on this endpoint (whether or not they
    /// produced a movement event).
    #[cfg(feature = "selftest")]
    pub(super) ptr_reports: u32,
    /// Report count per report ID (index 0 = reports without an ID byte);
    /// diagnostics only: shows whether e.g. mouse report ID 2 ever arrives.
    #[cfg(feature = "selftest")]
    pub(super) id_counts: [u32; 16],
    /// Transfer completions with an error code.
    #[cfg(feature = "selftest")]
    pub(super) errors: u32,
    /// A transfer failed; `poll()` resets and re-arms the endpoint.
    pub(super) needs_reset: bool,
    /// First few non-empty raw reports (hex samples for the boot console,
    /// selftest builds only): `samples[i]` holds `sample_len[i]` bytes;
    /// `sample_printed` tracks how many of them have already been shown by
    /// `dump_new_samples()`.
    #[cfg(feature = "selftest")]
    pub(super) samples: [[u8; 16]; 6],
    #[cfg(feature = "selftest")]
    pub(super) sample_len: [u8; 6],
    /// Actual transfer length of each sample (may exceed `sample_len`, which
    /// is capped at the 16-byte diagnostic buffer).
    #[cfg(feature = "selftest")]
    pub(super) sample_actual: [u8; 6],
    #[cfg(feature = "selftest")]
    pub(super) sample_n: u8,
    #[cfg(feature = "selftest")]
    pub(super) sample_printed: u8,
    /// Raw report descriptor of this interface (up to 512 bytes) for the
    /// boot-screen diagnostics (selftest builds only), plus the length the
    /// HID descriptor declared.
    #[cfg(feature = "selftest")]
    pub(super) desc_buf: [u8; 512],
    #[cfg(feature = "selftest")]
    pub(super) desc_len: u16,
    #[cfg(feature = "selftest")]
    pub(super) desc_declared: u16,
}

impl HidEndpoint {
    /// Bytes requested per interrupt-IN TRB (computed once from the largest
    /// report and the endpoint's wMaxPacketSize).
    pub(super) fn trb_len(&self) -> usize {
        self.trb_len
    }

    pub(super) fn has_keyboard(&self) -> bool {
        self.kbd
    }

    pub(super) fn has_mouse(&self) -> bool {
        self.mouse
    }

    /// True when `bytes` matches one of the raw reports already sampled.
    #[cfg(feature = "selftest")]
    pub(super) fn already_sampled(&self, bytes: &[u8]) -> bool {
        let n = bytes.len().min(self.samples[0].len());
        for i in 0..self.sample_n as usize {
            if self.sample_len[i] as usize == n && self.samples[i][..n] == bytes[..n] {
                return true;
            }
        }
        false
    }

    /// Decode one interrupt-IN report: record a diagnostic sample (selftest
    /// builds) and push the decoded input events into the unified input ring.
    pub(super) fn handle_report(&mut self, raw: &[u8], pointer: &mut input::UsbPointer) {
        // Keep a few raw samples for the boot-screen diagnostics (selftest
        // builds only) so a mouse/keyboard collection that produces reports
        // without a decoded event can be told apart from one that stays
        // silent. On map endpoints prefer pointer-collection reports (plus
        // the very first report seen) so keyboard traffic does not fill the
        // samples before the mouse is moved.
        #[cfg(feature = "selftest")]
        {
            let actual = raw.len();
            let want_sample = match &self.decoder {
                HidDecoder::Keyboard(_) => false,
                HidDecoder::BootMouse(_) => true,
                HidDecoder::Map(map) => {
                    map.is_pointer_report(raw) || self.sample_n == 0 || !self.already_sampled(raw)
                }
            };
            if want_sample && (self.sample_n as usize) < self.samples.len() {
                let slot = self.sample_n as usize;
                let n = actual.min(self.samples[slot].len());
                self.samples[slot][..n].copy_from_slice(&raw[..n]);
                self.sample_len[slot] = n as u8;
                self.sample_actual[slot] = actual.min(255) as u8;
                self.sample_n += 1;
                SAMPLE_PENDING.store(true, Ordering::Relaxed);
            }
        }
        match &mut self.decoder {
            HidDecoder::Keyboard(kbd) => {
                let blank = KeyEvent {
                    key: Key::Up,
                    pressed: false,
                    source: input::Source::Usb,
                };
                let mut out = [blank; HID_MAX_KEY_EVENTS];
                let n = kbd.feed(raw, &mut out);
                for ev in &out[..n] {
                    input::push_event(InputEvent::Key(*ev));
                }
                #[cfg(feature = "selftest")]
                {
                    self.report_count += 1;
                }
            }
            HidDecoder::BootMouse(mouse) => {
                let ev = mouse.feed(raw);
                if let Some(ev) = ev {
                    pointer.submit(InputEvent::Mouse(ev));
                }
                #[cfg(feature = "selftest")]
                {
                    self.report_count += 1;
                    self.ptr_reports += 1;
                }
            }
            HidDecoder::Map(map) => {
                let blank = KeyEvent {
                    key: Key::Up,
                    pressed: false,
                    source: input::Source::Usb,
                };
                let mut out = [blank; HID_MAX_KEY_EVENTS];
                let (n, ptr_ev) = map.feed(raw, &mut out);
                for ev in &out[..n] {
                    input::push_event(InputEvent::Key(*ev));
                }
                if let Some(ev) = ptr_ev {
                    pointer.submit(ev);
                }
                #[cfg(feature = "selftest")]
                {
                    let id = if map.uses_report_ids() { raw[0] } else { 0 };
                    if (id as usize) < self.id_counts.len() {
                        self.id_counts[id as usize] += 1;
                    }
                    if map.is_pointer_report(raw) {
                        self.ptr_reports += 1;
                    }
                    self.report_count += 1;
                }
            }
        }
    }
}

/// Arm a HID endpoint's ring: `HID_EP_TRBS` Normal TRBs with IOC, one per
/// report slot, then ring the endpoint doorbell.
pub(super) fn arm_hid_ring(ep: &mut HidEndpoint, db: u64) {
    let len = ep.trb_len();
    let base = ep.report_buf.phys();
    for i in 0..HID_EP_TRBS {
        let addr = base + (i * HID_REPORT_SLOT) as u64;
        ep.ring.push(
            addr as u32,
            (addr >> 32) as u32,
            len as u32,
            (TRB_NORMAL << TRB_TYPE_SHIFT) | TRB_IOC,
        );
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    write32(db, ep.slot_id as u64 * 4, ep.ep_dci as u32);
}

/// How one HID interface is driven after classification.
#[derive(Clone)]
pub(super) enum HidSetup {
    BootKeyboard,
    BootMouse,
    /// Report-descriptor driven decoding. `boot_iface` is true when the
    /// interface is a boot HID interface (subclass 1) switched to report
    /// protocol so a secondary pointer collection can be read; false for
    /// generic subclass-0 interfaces.
    Map {
        map: Box<HidReportMap>,
        boot_iface: bool,
    },
}

/// TRB transfer length for one report: one or more whole packets of
/// `wMaxPacketSize`, so a short packet or an exact-length report ends the
/// TRB after exactly one report, capped at the report slot size.
pub(super) fn hid_trb_len(mps: u16, max_report_len: usize) -> usize {
    let mps = (mps as usize).max(1);
    let need = max_report_len.max(1);
    let len = if need <= mps {
        mps
    } else {
        need.div_ceil(mps) * mps
    };
    len.clamp(1, HID_REPORT_SLOT)
}

/// Bring up one parsed HID interface (stage 5d): SET_CONFIGURATION once per
/// device, HID SET_IDLE(0) and the protocol request, Configure Endpoint,
/// then arm the interrupt-IN ring. Any failure is returned to the caller,
/// which logs it and keeps the other interfaces working.
pub(super) fn setup_hid_endpoint(
    ci: usize,
    info: &HidInterface,
    setup: HidSetup,
    report_desc: &[u8],
) -> Result<HidEndpoint> {
    let slot_id = info.slot_id;

    // 1. Put the device in the Configured state (once per device).
    let need_config = {
        let handle = ctrl(ci)?;
        let guard = handle.lock();
        match guard.devices.iter().find(|d| d.slot_id == slot_id) {
            Some(d) => !d.configured,
            None => return Err(Error::missing("xhci: no such USB slot")),
        }
    };
    if need_config {
        control_no_data(
            ci,
            slot_id,
            set_configuration_setup(info.config_value),
            500_000,
        )?;
        if let Ok(handle) = ctrl(ci) {
            let mut guard = handle.lock();
            if let Some(d) = guard.devices.iter_mut().find(|d| d.slot_id == slot_id) {
                d.configured = true;
            }
        }
    }

    // 2. HID class requests. Idle 0 = report only on change (boot devices
    //    require it; generic HID devices get it best-effort). Boot interfaces
    //    normally switch to the boot report format; a boot interface that
    //    also exposes a pointer collection switches to report protocol
    //    instead so its report descriptor (report IDs) is honoured. Generic
    //    interfaces keep their report-descriptor format.
    let (kbd, mouse, max_report_len, decoder) = match setup {
        HidSetup::BootKeyboard => {
            control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_IDLE, info.interface),
                500_000,
            )?;
            control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_PROTOCOL, info.interface),
                500_000,
            )?;
            (
                true,
                false,
                HID_KBD_REPORT_LEN,
                HidDecoder::Keyboard(HidKeyboardDecoder::new()),
            )
        }
        HidSetup::BootMouse => {
            control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_IDLE, info.interface),
                500_000,
            )?;
            control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_PROTOCOL, info.interface),
                500_000,
            )?;
            (
                false,
                true,
                4,
                HidDecoder::BootMouse(HidMouseDecoder::new()),
            )
        }
        HidSetup::Map { map, boot_iface } => {
            // SET_IDLE is optional: a HID device that ignores it still reports.
            crate::error::best_effort(control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_IDLE, info.interface),
                500_000,
            ));
            if boot_iface {
                // wValue 1 = report protocol (wValue 0 is boot protocol).
                control_no_data(
                    ci,
                    slot_id,
                    hid_class_setup_value(HID_REQ_SET_PROTOCOL, 1, info.interface),
                    500_000,
                )?;
            }
            (
                map.has_keyboard(),
                map.has_pointer(),
                map.max_report_len(),
                HidDecoder::Map(Box::new(HidMapDecoder::new(*map))),
            )
        }
    };

    // 3. Interrupt-IN ring, report slots and the endpoint context.
    let ring = TrbRing::new(HID_EP_TRBS)?;
    let report_buf = DmaBuffer::alloc(1)?;
    report_buf.zero();
    configure_endpoint(ci, slot_id, info, ring.phys)?;

    let db = {
        let handle = ctrl(ci)?;
        let guard = handle.lock();
        guard.db
    };
    #[cfg(feature = "selftest")]
    let (desc_buf, desc_len) = {
        let mut desc_buf = [0u8; 512];
        let desc_len = report_desc.len().min(desc_buf.len());
        desc_buf[..desc_len].copy_from_slice(&report_desc[..desc_len]);
        (desc_buf, desc_len as u16)
    };
    // `report_desc` is only consumed by the selftest diagnostics below.
    #[cfg(not(feature = "selftest"))]
    let _ = report_desc;
    let mut ep = HidEndpoint {
        ctrl: ci,
        slot_id,
        interface: info.interface,
        kbd,
        mouse,
        ep_addr: info.ep_addr,
        ep_dci: info.ep_dci,
        mps: info.mps,
        interval: info.interval,
        trb_len: hid_trb_len(info.mps, max_report_len),
        ring,
        report_buf,
        decoder,
        #[cfg(feature = "selftest")]
        report_count: 0,
        #[cfg(feature = "selftest")]
        ptr_reports: 0,
        #[cfg(feature = "selftest")]
        id_counts: [0; 16],
        #[cfg(feature = "selftest")]
        errors: 0,
        needs_reset: false,
        #[cfg(feature = "selftest")]
        samples: [[0; 16]; 6],
        #[cfg(feature = "selftest")]
        sample_len: [0; 6],
        #[cfg(feature = "selftest")]
        sample_actual: [0; 6],
        #[cfg(feature = "selftest")]
        sample_n: 0,
        #[cfg(feature = "selftest")]
        sample_printed: 0,
        #[cfg(feature = "selftest")]
        desc_buf,
        #[cfg(feature = "selftest")]
        desc_len,
        #[cfg(feature = "selftest")]
        desc_declared: info.report_len,
    };
    arm_hid_ring(&mut ep, db);
    Ok(ep)
}

/// Recover an errored interrupt-IN endpoint: put it in the Stopped state
/// (Reset Endpoint for a Halted endpoint, Stop Endpoint for a Running one),
/// Set TR Dequeue Pointer back to ring entry 0, restart the software ring
/// and re-arm all TRBs. Runs from `poll()` with the controller lock released.
pub(super) fn recover_hid_endpoint(ci: usize, slot_id: u8, ep_dci: u8) -> Result<()> {
    let ring_phys = {
        let handle = ctrl(ci)?;
        let guard = handle.lock();
        let c = &*guard;
        c.endpoints
            .iter()
            .find(|e| e.slot_id == slot_id && e.ep_dci == ep_dci)
            .ok_or(Error::missing("xhci: no such HID endpoint"))?
            .ring
            .phys
    };
    // After a transfer error the controller normally halts the endpoint, so
    // Reset Endpoint (Halted -> Stopped, data toggle cleared) succeeds. If
    // the endpoint is still Running, Reset Endpoint fails with Context State
    // Error (19) and Stop Endpoint (Running -> Stopped) is the right command.
    let reset = send_command_ep(ci, slot_id, ep_dci, 0, 0, 0, TRB_RESET_ENDPOINT, 1_000_000)?;
    if reset.code != COMPLETION_SUCCESS {
        kprintln!(
            "[usb] HID ep slot {} dci {} reset completion code {}",
            slot_id,
            ep_dci,
            reset.code
        );
        let stop = send_command_ep(ci, slot_id, ep_dci, 0, 0, 0, TRB_STOP_ENDPOINT, 1_000_000)?;
        if stop.code != COMPLETION_SUCCESS && stop.code != COMPLETION_CONTEXT_STATE {
            kprintln!(
                "[usb] HID ep slot {} dci {} stop completion code {}",
                slot_id,
                ep_dci,
                stop.code
            );
        }
    }
    let ptr = ring_phys | 1; // DCS = 1
    let comp = send_command_ep(
        ci,
        slot_id,
        ep_dci,
        ptr as u32,
        (ptr >> 32) as u32,
        0,
        TRB_SET_TR_DEQUEUE,
        1_000_000,
    )?;
    if comp.code != COMPLETION_SUCCESS {
        kprintln!(
            "[usb] HID ep slot {} dci {} Set TR Dequeue Pointer completion code {}",
            slot_id,
            ep_dci,
            comp.code
        );
        return Err(Error::hardware(
            "xhci: Set TR Dequeue Pointer command failed",
        ));
    }
    let handle = ctrl(ci)?;
    let mut guard = handle.lock();
    let c = &mut *guard;
    let db = c.db;
    let ep = c
        .endpoints
        .iter_mut()
        .find(|e| e.slot_id == slot_id && e.ep_dci == ep_dci)
        .ok_or(Error::missing("xhci: no such HID endpoint"))?;
    ep.ring.reset();
    arm_hid_ring(ep, db);
    Ok(())
}
