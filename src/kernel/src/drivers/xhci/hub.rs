//! USB 2.0 hub support: hub-class requests, downstream port enumeration and
//! the skipped-interface diagnostics record.

use super::*;

/// A HID interface (or one of its interrupt-IN endpoints) that was found in a
/// configuration descriptor but not configured (no keyboard/pointer layout in
/// its report descriptor, or endpoint setup failed). Kept for the boot-screen
/// diagnostics (selftest builds only) so a skipped generic HID interface
/// (which may be a mouse on a composite device) is visible with its raw report
/// descriptor.
#[cfg(feature = "selftest")]
pub(super) struct SkippedHid {
    pub(super) ctrl: usize,
    pub(super) slot_id: u8,
    pub(super) interface: u8,
    pub(super) ep_addr: u8,
    pub(super) mps: u16,
    pub(super) interval: u8,
    pub(super) report_len: u16,
    pub(super) desc: Vec<u8>,
    pub(super) reason: String,
}

/// Downstream port state of one enumerated hub, kept for the boot-screen
/// diagnostics (selftest builds only): shows which hub port a device (e.g. a
/// mouse that never appeared as a root-port device) is attached to.
#[cfg(feature = "selftest")]
pub(super) struct HubDiag {
    pub(super) slot_id: u8,
    pub(super) ports: u8,
    /// (port number, port status word, child slot id or 0) for connected ports.
    pub(super) connected: Vec<(u8, u16, u8)>,
}

/// Fill an Input Context that updates only the Slot Context of a hub: Hub
/// bit + Number of Ports (bNbrPorts) so the controller can use the hub as a
/// Transaction Translator for its full/low-speed downstream devices.
pub(super) fn write_hub_slot_context(
    buf: &DmaBuffer,
    ctx_size: usize,
    path: &DevPath,
    speed: u32,
    hub_ports: u8,
) {
    let va = buf.virt_ptr() as u64;
    write32(va, 0x00, 0);
    write32(va, 0x04, 1 << CTX_SLOT);
    let s = ((1 + CTX_SLOT) * ctx_size) as u64;
    let d = slot_dwords(path, speed, true, hub_ports, 1);
    for (i, w) in d.iter().enumerate() {
        write32(va, s + (i as u64) * 4, *w);
    }
}

/// Mark a slot as a hub in the controller's Slot Context (Configure Endpoint
/// with only the Slot Context added).
pub(super) fn configure_hub_slot(ci: usize, slot_id: u8, hub_ports: u8) -> Result<()> {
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
        write_hub_slot_context(&dev.in_ctx, ctx_size, &dev.path, dev.speed, hub_ports);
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
        return Err(Error::hardware(
            "xhci: Configure Endpoint (hub slot) command failed",
        ));
    }
    Ok(())
}

/// Standard hub class request setup packets (USB 2.0 11.24): GetPortStatus is
/// a class IN request to the "other" recipient (0xA3), Set/ClearPortFeature
/// are class OUT requests to the "other" recipient (0x23) with wValue =
/// feature selector and wIndex = 1-based port number.
pub(super) fn hub_port_status_setup(port: u8) -> [u8; 8] {
    [0xA3, HUB_REQ_GET_STATUS, 0, 0, port, 0, 4, 0]
}

pub(super) fn hub_port_feature_setup(set: bool, port: u8, feature: u16) -> [u8; 8] {
    [
        0x23,
        if set {
            HUB_REQ_SET_FEATURE
        } else {
            HUB_REQ_CLEAR_FEATURE
        },
        feature as u8,
        (feature >> 8) as u8,
        port,
        0,
        0,
        0,
    ]
}

/// GetPortStatus: returns (wPortStatus, wPortChange).
pub(super) fn hub_get_port_status(ci: usize, slot_id: u8, port: u8) -> Result<(u16, u16)> {
    let mut buf = [0u8; 4];
    let n = control_in(ci, slot_id, hub_port_status_setup(port), &mut buf, 200_000)?;
    if n < 4 {
        return Err(Error::corrupt("xhci: short hub port status"));
    }
    Ok((
        u16::from_le_bytes([buf[0], buf[1]]),
        u16::from_le_bytes([buf[2], buf[3]]),
    ))
}

pub(super) fn hub_set_port_feature(ci: usize, slot_id: u8, port: u8, feature: u16) -> Result<()> {
    control_no_data(
        ci,
        slot_id,
        hub_port_feature_setup(true, port, feature),
        200_000,
    )
}

pub(super) fn hub_clear_port_feature(ci: usize, slot_id: u8, port: u8, feature: u16) -> Result<()> {
    control_no_data(
        ci,
        slot_id,
        hub_port_feature_setup(false, port, feature),
        200_000,
    )
}

/// Bring up a hub-class device and enumerate its downstream ports (USB 2.0
/// chapter 11). USB 2.0 hubs are followed: a high-speed hub (single- or
/// multi-TT, protocol 1/2) hands its full/low-speed downstream devices to the
/// controller's Transaction Translator through the Slot Context TT fields,
/// which is where a mouse behind a USB2 hub sits. SuperSpeed hubs use a
/// different port status layout and are left alone (the hub itself is still
/// registered and shown in the log).
pub(super) fn enumerate_hub(
    ci: usize,
    slot_id: u8,
    path: DevPath,
    speed: u32,
    dev_protocol: u8,
    cfg: &[u8],
) -> Result<EnumOutcome> {
    let mut devices = 1usize;
    let mut hids: Vec<HidInterface> = Vec::new();
    let proto_name = match dev_protocol {
        0 => "full-speed",
        1 => "high-speed single-TT",
        2 => "high-speed multi-TT",
        3 => "super-speed",
        _ => "unknown",
    };

    // Hub descriptor: bNbrPorts, wHubCharacteristics, bPwrOn2PwrGood (2 ms).
    let mut hd = [0u8; 16];
    let setup = [
        0xA0,
        HUB_REQ_GET_DESCRIPTOR,
        0x00,
        DESC_HUB,
        0,
        0,
        hd.len() as u8,
        0,
    ];
    match control_in(ci, slot_id, setup, &mut hd, 500_000) {
        Ok(n) if n >= 7 && hd[1] == DESC_HUB => {}
        Ok(_) => {
            kprintln!("[usb] hub slot {}: bad hub descriptor", slot_id);
            return Ok(EnumOutcome {
                #[cfg(feature = "selftest")]
                slot: slot_id,
                devices,
                hids,
            });
        }
        Err(e) => {
            kprintln!(
                "[usb] hub slot {}: hub descriptor read failed: {}",
                slot_id,
                e
            );
            return Ok(EnumOutcome {
                #[cfg(feature = "selftest")]
                slot: slot_id,
                devices,
                hids,
            });
        }
    };
    let nports = hd[2];
    let chars = u16::from_le_bytes([hd[3], hd[4]]);
    let pwr_good = hd[5];
    let cfg_value = cfg.get(5).copied().unwrap_or(1);
    kprintln!(
        "[usb] hub slot {}: {} port(s), char {:#06x}, power-on {} ms, {}",
        slot_id,
        nports,
        chars,
        pwr_good as u32 * 2,
        proto_name
    );

    // Configure the hub, then mark the slot as a hub (Hub bit + Number of
    // Ports) so the controller can use it as a Transaction Translator.
    if let Err(e) = control_no_data(ci, slot_id, set_configuration_setup(cfg_value), 500_000) {
        kprintln!(
            "[usb] hub slot {}: SET_CONFIGURATION failed: {}",
            slot_id,
            e
        );
        return Ok(EnumOutcome {
            #[cfg(feature = "selftest")]
            slot: slot_id,
            devices,
            hids,
        });
    }
    {
        if let Ok(handle) = ctrl(ci) {
            let mut guard = handle.lock();
            if let Some(d) = guard.devices.iter_mut().find(|d| d.slot_id == slot_id) {
                d.configured = true;
                d.is_hub = true;
                d.hub_ports = nports;
            }
        }
    }
    if let Err(e) = configure_hub_slot(ci, slot_id, nports) {
        kprintln!(
            "[usb] hub slot {}: hub slot context update failed: {}",
            slot_id,
            e
        );
        return Ok(EnumOutcome {
            #[cfg(feature = "selftest")]
            slot: slot_id,
            devices,
            hids,
        });
    }

    // Only USB 2.0 hubs are followed (high-speed hubs with a TT, and
    // full-speed hubs). SuperSpeed hubs use a different port status layout
    // and are left alone.
    if (speed != 3 && speed != 1) || path.level > MAX_HUB_DEPTH {
        kprintln!(
            "[usb] hub slot {}: downstream ports skipped (speed {} level {} {})",
            slot_id,
            speed,
            path.level,
            proto_name
        );
        #[cfg(feature = "selftest")]
        {
            if let Ok(handle) = ctrl(ci) {
                let mut guard = handle.lock();
                guard.hubs.push(HubDiag {
                    slot_id,
                    ports: nports,
                    connected: Vec::new(),
                });
            }
        }
        return Ok(EnumOutcome {
            #[cfg(feature = "selftest")]
            slot: slot_id,
            devices,
            hids,
        });
    }

    // Power the downstream ports unless the hub has no power switching
    // (wHubCharacteristics bits 1:0: 0 = ganged, 1 = individual, 2 = none).
    if chars & 0x3 != 2 {
        for p in 1..=nports {
            // Best effort per port: power-on failures surface as missing CCS.
            crate::error::best_effort(hub_set_port_feature(ci, slot_id, p, HUB_FEAT_POWER));
        }
    }
    crate::task::thread::sleep_ms(pwr_good as u64 * 2 + 20);

    let multi_tt = dev_protocol == 2;
    let parent_hs = speed == 3;
    #[cfg(feature = "selftest")]
    let mut connected: Vec<(u8, u16, u8)> = Vec::new();
    for p in 1..=nports {
        // Clear a stale connect change latch before reading the status.
        // Best effort: clearing a stale latch is optional before the status read.
        crate::error::best_effort(hub_clear_port_feature(
            ci,
            slot_id,
            p,
            HUB_FEAT_C_CONNECTION,
        ));
        let Ok((status, _change)) = hub_get_port_status(ci, slot_id, p) else {
            continue;
        };
        if status & HUB_PORT_CONNECTION == 0 {
            continue;
        }
        // Reset the port and wait for the hub to report C_PORT_RESET.
        // Best effort: clearing a stale latch is optional before the reset.
        crate::error::best_effort(hub_clear_port_feature(ci, slot_id, p, HUB_FEAT_C_RESET));
        if let Err(e) = hub_set_port_feature(ci, slot_id, p, HUB_FEAT_RESET) {
            kprintln!(
                "[usb] hub slot {} port {}: reset request failed: {}",
                slot_id,
                p,
                e
            );
            continue;
        }
        let mut last = (status, 0u16);
        let done = device::wait_until(500_000, || match hub_get_port_status(ci, slot_id, p) {
            Ok((s, c)) => {
                last = (s, c);
                c & HUB_C_RESET != 0
            }
            Err(_) => false,
        });
        // Best effort: clearing a stale latch is optional before the reset.
        crate::error::best_effort(hub_clear_port_feature(ci, slot_id, p, HUB_FEAT_C_RESET));
        let (st, _ch) = hub_get_port_status(ci, slot_id, p).unwrap_or(last);
        if !done || st & HUB_PORT_ENABLE == 0 {
            kprintln!(
                "[usb] hub slot {} port {}: reset failed (status {:#06x} change {:#06x})",
                slot_id,
                p,
                st,
                last.1
            );
            continue;
        }
        let child_speed = if st & HUB_PORT_HIGH_SPEED != 0 {
            3
        } else if st & HUB_PORT_LOW_SPEED != 0 {
            2
        } else {
            1
        };
        let child = path.child(slot_id, p, parent_hs, multi_tt);
        kprintln!(
            "[usb] hub slot {} port {} connect ({}, route {:#x})",
            slot_id,
            p,
            speed_name(child_speed),
            child.route
        );
        match enumerate_device(ci, child, child_speed) {
            Ok(out) => {
                devices += out.devices;
                hids.extend(out.hids);
                #[cfg(feature = "selftest")]
                connected.push((p, st, out.slot));
            }
            Err(e) => {
                kprintln!(
                    "[usb] hub slot {} port {} enumerate failed: {}",
                    slot_id,
                    p,
                    e
                );
                #[cfg(feature = "selftest")]
                connected.push((p, st, 0));
            }
        }
    }
    #[cfg(feature = "selftest")]
    {
        if let Ok(handle) = ctrl(ci) {
            let mut guard = handle.lock();
            guard.hubs.push(HubDiag {
                slot_id,
                ports: nports,
                connected,
            });
        }
    }
    Ok(EnumOutcome {
        #[cfg(feature = "selftest")]
        slot: slot_id,
        devices,
        hids,
    })
}

/// Remember a HID interface/endpoint that was not configured so `dump_input`
/// can print it (with its raw report descriptor) on the boot screen (selftest
/// builds only).
#[cfg(feature = "selftest")]
pub(super) fn record_skipped(ci: usize, info: &HidInterface, desc: &[u8], reason: String) {
    if let Ok(handle) = ctrl(ci) {
        let mut guard = handle.lock();
        guard.skipped_hid.push(SkippedHid {
            ctrl: ci,
            slot_id: info.slot_id,
            interface: info.interface,
            ep_addr: info.ep_addr,
            mps: info.mps,
            interval: info.interval,
            report_len: info.report_len,
            desc: desc.to_vec(),
            reason,
        });
    }
}
