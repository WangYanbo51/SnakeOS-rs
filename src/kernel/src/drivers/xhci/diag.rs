//! Boot-screen and runtime diagnostics for the xHCI driver: endpoint
//! readiness, descriptor dumps and sampled HID reports.

use super::*;

// Note: every `let _ = write!(s, ...)` in this module targets a `String`,
// whose `fmt::Write` implementation is infallible.

/// Aggregate endpoint readiness across controllers for the boot-screen input
/// summary: (configured endpoints, any keyboard, any mouse/pointer).
pub(crate) fn ready_summary() -> (usize, bool, bool) {
    let mut configured = 0usize;
    let mut kbd = false;
    let mut mouse = false;
    for ci in 0..MAX_CONTROLLERS {
        let Ok(handle) = ctrl(ci) else {
            continue;
        };
        let guard = handle.lock();
        configured += guard.endpoints.len();
        kbd |= guard.endpoints.iter().any(|e| e.has_keyboard());
        mouse |= guard.endpoints.iter().any(|e| e.has_mouse());
    }
    (configured, kbd, mouse)
}

/// One endpoint's diagnostic snapshot (collected under the controller lock,
/// printed after it is released).
struct EpDiag {
    ctrl: usize,
    slot_id: u8,
    interface: u8,
    ep_addr: u8,
    ep_dci: u8,
    mps: u16,
    interval: u8,
    trb_len: usize,
    kbd: bool,
    mouse: bool,
    kind: &'static str,
    map: Option<(usize, bool, usize, bool, bool)>,
    layouts: Vec<String>,
    desc: Vec<u8>,
    desc_declared: u16,
    reports: u32,
    ptr_reports: u32,
    id_counts: [u32; 16],
    errors: u32,
}

struct DevDiag {
    ctrl: usize,
    slot_id: u8,
    vendor: u16,
    product: u16,
    class: u8,
    subclass: u8,
    protocol: u8,
    name: String,
    /// Parent hub slot/port (0:0 = directly on a root port).
    hub_slot: u8,
    hub_port: u8,
    cfg: String,
}

struct SkipDiag {
    ctrl: usize,
    slot_id: u8,
    interface: u8,
    ep_addr: u8,
    mps: u16,
    interval: u8,
    report_len: u16,
    desc: Vec<u8>,
    reason: String,
}

fn layout_text(l: HidReportLayout) -> String {
    let mut s = String::new();
    match l {
        HidReportLayout::Pointer(p) => {
            let kind = if p.absolute { "abs" } else { "rel" };
            let _ = write!(
                s,
                "ptr id {} body {}b ({} B total) btn@{}x{} X {}b@{} [{}..{}] {} Y {}b@{} [{}..{}] {}",
                p.report_id,
                p.report_bits,
                p.report_len() + if p.report_id != 0 { 1 } else { 0 },
                p.buttons_bit,
                p.buttons_count,
                p.x_bits,
                p.x_bit,
                p.x_min,
                p.x_max,
                kind,
                p.y_bits,
                p.y_bit,
                p.y_min,
                p.y_max,
                kind,
            );
        }
        HidReportLayout::Keyboard(k) => {
            let _ = write!(
                s,
                "kbd id {} body {}b ({} B total) keys@{}x{}x{}b",
                k.report_id,
                k.report_bits,
                k.report_len() + if k.report_id != 0 { 1 } else { 0 },
                k.keys_bit,
                k.keys_count,
                k.keys_bits
            );
        }
    }
    s
}

pub(super) fn hex_text(bytes: &[u8], out: &mut [u8]) -> usize {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut pos = 0usize;
    for &b in bytes {
        if pos + 3 > out.len() {
            break;
        }
        out[pos] = DIGITS[(b >> 4) as usize];
        out[pos + 1] = DIGITS[(b & 0x0F) as usize];
        out[pos + 2] = b' ';
        pos += 3;
    }
    pos
}

/// Compact interface/endpoint listing of a raw configuration descriptor:
/// `| if 0(03:01:01) ep0x81(i1,mps 8) | if 1(ff:00:00) ...`.
fn cfg_summary(cfg: &[u8]) -> String {
    let mut s = String::new();
    let mut off = 0usize;
    while off + 2 <= cfg.len() {
        let blen = cfg[off] as usize;
        let btype = cfg[off + 1];
        if blen < 2 || off + blen > cfg.len() {
            break;
        }
        match btype {
            DESC_INTERFACE if blen >= 9 => {
                let _ = write!(
                    s,
                    " | if {}({:02x}:{:02x}:{:02x})",
                    cfg[off + 2],
                    cfg[off + 5],
                    cfg[off + 6],
                    cfg[off + 7]
                );
            }
            DESC_ENDPOINT if blen >= 7 => {
                let addr = cfg[off + 2];
                let attr = cfg[off + 3];
                let mps = (cfg[off + 4] as u16) | ((cfg[off + 5] as u16) << 8);
                let _ = write!(
                    s,
                    " ep{:#04x}({}{},mps {})",
                    addr,
                    if addr & 0x80 != 0 { "i" } else { "o" },
                    attr & 0x03,
                    mps & 0x07FF
                );
            }
            _ => {}
        }
        off += blen;
    }
    s
}

/// Boot-screen HID endpoint summary: device list with every interface /
/// endpoint from the configuration descriptor, one `[input] usb ...` line per
/// configured endpoint, the decoded report-map layouts and the raw report
/// descriptor hex. Printed near the end of boot so it stays visible instead
/// of scrolling away with the enumeration logs.
pub(crate) fn dump_input() {
    if cfg!(feature = "hid-diag") {
        // `hid-diag` builds print the compact `dump_hid_diag` panel instead.
        return;
    }
    let mut devs: Vec<DevDiag> = Vec::new();
    let mut list: Vec<EpDiag> = Vec::new();
    let mut skips: Vec<SkipDiag> = Vec::new();
    type HubDiag = (usize, u8, u8, Vec<(u8, u16, u8)>);
    let mut hubs: Vec<HubDiag> = Vec::new();
    let mut xhci_ports: Vec<(usize, usize, Vec<String>)> = Vec::new();
    for ci in 0..MAX_CONTROLLERS {
        let Ok(handle) = ctrl(ci) else {
            continue;
        };
        let guard = handle.lock();
        let c = &*guard;
        // Live root-port state of this controller: shows a connected port
            // that never produced a device (e.g. a device behind a hub or a
            // port whose reset failed).
            let mut ports: Vec<String> = Vec::new();
            for p in 0..c.max_ports {
                let sc = read32(c.op, OP_PORTSC + (p as u64) * 0x10);
                let mut s = String::new();
                if sc & PORTSC_CCS != 0 {
                    let _ = write!(
                        s,
                        "p{}=C{}{}/s{}/l{}",
                        p + 1,
                        if sc & PORTSC_PED != 0 { 'E' } else { '-' },
                        if sc & PORTSC_PP != 0 { 'P' } else { '-' },
                        (sc >> PORTSC_SPEED_SHIFT) & 0xF,
                        (sc >> PORTSC_PLS_SHIFT) & 0xF
                    );
                } else {
                    let _ = write!(s, "p{}=---", p + 1);
                }
                ports.push(s);
            }
            xhci_ports.push((ci, c.max_ports, ports));
            for h in c.hubs.iter() {
                hubs.push((ci, h.slot_id, h.ports, h.connected.clone()));
            }
            for d in c.devices.iter() {
                devs.push(DevDiag {
                    ctrl: ci,
                    slot_id: d.slot_id,
                    vendor: d.vendor,
                    product: d.product,
                    class: d.dev_class,
                    subclass: d.dev_subclass,
                    protocol: d.dev_protocol,
                    name: d.product_name.clone(),
                    hub_slot: d.path.hub_slot,
                    hub_port: d.path.hub_port,
                    cfg: cfg_summary(&d.cfg_desc),
                });
            }
            for sk in c.skipped_hid.iter() {
                skips.push(SkipDiag {
                    ctrl: sk.ctrl,
                    slot_id: sk.slot_id,
                    interface: sk.interface,
                    ep_addr: sk.ep_addr,
                    mps: sk.mps,
                    interval: sk.interval,
                    report_len: sk.report_len,
                    desc: sk.desc.clone(),
                    reason: sk.reason.clone(),
                });
            }
            for ep in c.endpoints.iter() {
                let (kind, map, layouts) = match &ep.decoder {
                    HidDecoder::Keyboard(_) => ("boot-kbd", None, Vec::new()),
                    HidDecoder::BootMouse(_) => ("boot-mouse", None, Vec::new()),
                    HidDecoder::Map(m) => {
                        let mut ls = Vec::new();
                        for i in 0..m.map_len() {
                            if let Some(l) = m.map_get(i) {
                                ls.push(layout_text(l));
                            }
                        }
                        ("map", Some(m.summary()), ls)
                    }
                };
                list.push(EpDiag {
                    ctrl: ci,
                    slot_id: ep.slot_id,
                    interface: ep.interface,
                    ep_addr: ep.ep_addr,
                    ep_dci: ep.ep_dci,
                    mps: ep.mps,
                    interval: ep.interval,
                    trb_len: ep.trb_len(),
                    kbd: ep.kbd,
                    mouse: ep.mouse,
                    kind,
                    map,
                    layouts,
                    desc: ep.desc_buf[..ep.desc_len as usize].to_vec(),
                    desc_declared: ep.desc_declared,
                    reports: ep.report_count,
                    ptr_reports: ep.ptr_reports,
                    id_counts: ep.id_counts,
                    errors: ep.errors,
                });
            }
    }
    for (ci, n, ports) in xhci_ports.iter() {
        let mut s = String::new();
        for p in ports.iter() {
            s.push(' ');
            s.push_str(p);
        }
        kprintln!("[input] xhci #{} ports {}:{}", ci, n, s);
    }
    for d in devs.iter() {
        let mut via = String::new();
        if d.hub_slot != 0 {
            let _ = write!(via, " via hub {}:{}", d.hub_slot, d.hub_port);
        }
        kprintln!(
            "[input] usb dev #{} slot {} {:04x}:{:04x} {:02x}:{:02x}:{:02x} \"{}\"{}{}",
            d.ctrl,
            d.slot_id,
            d.vendor,
            d.product,
            d.class,
            d.subclass,
            d.protocol,
            d.name,
            via,
            d.cfg
        );
    }
    for (ci, slot, ports, connected) in hubs.iter() {
        let mut s = String::new();
        for (p, st, child) in connected.iter() {
            let spd = if st & HUB_PORT_HIGH_SPEED != 0 {
                "high"
            } else if st & HUB_PORT_LOW_SPEED != 0 {
                "low"
            } else {
                "full"
            };
            let _ = write!(
                s,
                " p{} {}/{}->slot {}",
                p,
                if st & HUB_PORT_ENABLE != 0 { "en" } else { "dis" },
                spd,
                child
            );
        }
        if s.is_empty() {
            s.push_str(" none");
        }
        kprintln!(
            "[input] usb hub #{} slot {} {} port(s):{}",
            ci,
            slot,
            ports,
            s
        );
    }
    for e in list.iter() {
        match e.map {
            Some((nrep, ids, max_len, mk, mp)) => kprintln!(
                "[input] usb #{} slot {} iface {} ep {:#04x} dci {} mps {} int {} trb {} desc {}/{} B {} kbd {} mouse {} map {} report(s) ids {} max {} B kbd {} ptr {} reports {} ptr_reports {} errors {}",
                e.ctrl,
                e.slot_id,
                e.interface,
                e.ep_addr,
                e.ep_dci,
                e.mps,
                e.interval,
                e.trb_len,
                e.desc.len(),
                e.desc_declared,
                e.kind,
                u8::from(e.kbd),
                u8::from(e.mouse),
                nrep,
                u8::from(ids),
                max_len,
                u8::from(mk),
                u8::from(mp),
                e.reports,
                e.ptr_reports,
                e.errors
            ),
            None => kprintln!(
                "[input] usb #{} slot {} iface {} ep {:#04x} dci {} mps {} int {} trb {} desc {}/{} B {} kbd {} mouse {} reports {} ptr_reports {} errors {}",
                e.ctrl,
                e.slot_id,
                e.interface,
                e.ep_addr,
                e.ep_dci,
                e.mps,
                e.interval,
                e.trb_len,
                e.desc.len(),
                e.desc_declared,
                e.kind,
                u8::from(e.kbd),
                u8::from(e.mouse),
                e.reports,
                e.ptr_reports,
                e.errors
            ),
        }
        for (i, l) in e.layouts.iter().enumerate() {
            kprintln!("[input] usb map iface {} ep {:#04x} report {}: {}", e.interface, e.ep_addr, i, l);
        }
        let mut ids_text = String::new();
        for (id, count) in e.id_counts.iter().enumerate() {
            if *count != 0 {
                let _ = write!(ids_text, " {}:{}", id, count);
            }
        }
        if ids_text.is_empty() {
            ids_text.push_str(" none");
        }
        kprintln!(
            "[input] usb ids iface {} ep {:#04x} (id:reports):{}",
            e.interface,
            e.ep_addr,
            ids_text
        );
        let mut off = 0usize;
        while off < e.desc.len() {
            let n = (e.desc.len() - off).min(24);
            let mut hex = [b' '; 72];
            let pos = hex_text(&e.desc[off..off + n], &mut hex);
            let text = core::str::from_utf8(&hex[..pos]).unwrap_or("?");
            kprintln!(
                "[input] usb desc iface {} ep {:#04x} @{}: {}",
                e.interface,
                e.ep_addr,
                off,
                text
            );
            off += n;
        }
    }
    for sk in skips.iter() {
        kprintln!(
            "[input] usb skip #{} slot {} iface {} ep {:#04x} mps {} int {} desc {}/{} B: {}",
            sk.ctrl,
            sk.slot_id,
            sk.interface,
            sk.ep_addr,
            sk.mps,
            sk.interval,
            sk.desc.len(),
            sk.report_len,
            sk.reason
        );
        let mut off = 0usize;
        while off < sk.desc.len() {
            let n = (sk.desc.len() - off).min(24);
            let mut hex = [b' '; 72];
            let pos = hex_text(&sk.desc[off..off + n], &mut hex);
            let text = core::str::from_utf8(&hex[..pos]).unwrap_or("?");
            kprintln!(
                "[input] usb skip desc iface {} ep {:#04x} @{}: {}",
                sk.interface,
                sk.ep_addr,
                off,
                text
            );
            off += n;
        }
    }
}

/// Print any raw HID reports sampled since the last call (first reports per
/// endpoint, pointer-collection reports preferred). Lets the boot console
/// (also in the demo, via F1) show what a mouse endpoint actually sends.
/// Cheap when nothing new arrived: one atomic swap, no controller lock.
pub(crate) fn dump_new_samples() {
    if cfg!(feature = "hid-diag") {
        // `hid-diag` builds log raw pointer reports directly from
        // `on_hid_transfer` (`[hidd] ...` lines) instead of the sample buffer.
        return;
    }
    if !SAMPLE_PENDING.swap(false, Ordering::Relaxed) {
        return;
    }
    type SampleRow = (u8, u8, usize, u8, u8, u8, [u8; 16], u32, u32);
    let mut rows: Vec<SampleRow> = Vec::new();
    for ci in 0..MAX_CONTROLLERS {
        let Ok(handle) = ctrl(ci) else {
            continue;
        };
        let mut guard = handle.lock();
        let c = &mut *guard;
        for ep in c.endpoints.iter_mut() {
                while ep.sample_printed < ep.sample_n {
                    let i = ep.sample_printed as usize;
                    rows.push((
                        ep.slot_id,
                        ep.ep_dci,
                        i + 1,
                        ep.sample_n,
                        ep.sample_len[i],
                        ep.sample_actual[i],
                        ep.samples[i],
                        ep.report_count,
                        ep.ptr_reports,
                    ));
                    ep.sample_printed += 1;
                }
            }
    }
    for (slot_id, ep_dci, nth, total, len, actual, bytes, reports, ptr_reports) in rows {
        let mut hex = [b' '; 48];
        let pos = hex_text(&bytes[..len as usize], &mut hex);
        let text = core::str::from_utf8(&hex[..pos]).unwrap_or("?");
        kprintln!(
            "[usb] ep slot {} dci {} sample #{}/{} (actual {} B, shown {} B, reports {}, ptr {}) : {}",
            slot_id,
            ep_dci,
            nth,
            total,
            actual,
            len,
            reports,
            ptr_reports,
            text
        );
    }
}

/// Compact one-screen HID diagnostic panel (`hid-diag` builds only): device
/// and interface list, configured HID endpoints with decoder kind and parsed
/// report layouts, report descriptors for pointer-capable boot interfaces and
/// small pointer maps plus skipped HID interfaces. Raw pointer reports are
/// logged below it by `HidEndpoint::diag_observe` as they arrive
/// (`[hidd] btn|mov|abs|raw ...` lines).
#[cfg(feature = "hid-diag")]
pub(crate) fn dump_hid_diag() {
    let mut out: Vec<String> = Vec::new();
    out.push(String::from("[hidd] ==== SnakeOS HID diag ===="));
    for ci in 0..MAX_CONTROLLERS {
        let Ok(handle) = ctrl(ci) else {
            continue;
        };
        let guard = handle.lock();
        let c = &*guard;
        let mut ports = String::new();
        for p in 0..c.max_ports {
            let sc = read32(c.op, OP_PORTSC + (p as u64) * 0x10);
            if sc & PORTSC_CCS != 0 {
                let _ = write!(
                    ports,
                    " p{}=s{}{}",
                    p + 1,
                    (sc >> PORTSC_SPEED_SHIFT) & 0xF,
                    if sc & PORTSC_PED != 0 { "E" } else { "-" }
                );
            }
        }
        let mut s = String::new();
        let _ = write!(s, "[hidd] xhci #{} ports {}:{}", ci, c.max_ports, ports);
        out.push(s);
        for d in c.devices.iter() {
            let via = if d.path.hub_slot != 0 {
                let mut v = String::new();
                let _ = write!(v, " hub {}:{}", d.path.hub_slot, d.path.hub_port);
                v
            } else {
                String::new()
            };
            let mut s = String::new();
            let _ = write!(
                s,
                "[hidd] dev #{} s{} {:04x}:{:04x} {:02x}:{:02x}:{:02x} \"{}\"{} |{}",
                ci,
                d.slot_id,
                d.vendor,
                d.product,
                d.dev_class,
                d.dev_subclass,
                d.dev_protocol,
                d.product_name,
                via,
                cfg_summary(&d.cfg_desc)
            );
            out.push(s);
        }
        for h in c.hubs.iter() {
            let mut s = String::new();
            let _ = write!(s, "[hidd] hub s{} {}p:", h.slot_id, h.ports);
            for (p, st, child) in h.connected.iter() {
                let speed = if st & HUB_PORT_HIGH_SPEED != 0 {
                    "H"
                } else if st & HUB_PORT_LOW_SPEED != 0 {
                    "L"
                } else {
                    "F"
                };
                let _ = write!(
                    s,
                    " p{} {}{}->s{}",
                    p,
                    if st & HUB_PORT_ENABLE != 0 { "en" } else { "dis" },
                    speed,
                    child
                );
            }
            out.push(s);
        }
        for ep in c.endpoints.iter() {
            let (kind, extra, layouts) = match &ep.decoder {
                HidDecoder::Keyboard(_) => ("boot-kbd", String::new(), Vec::new()),
                HidDecoder::BootMouse(_) => ("boot-mouse", String::new(), Vec::new()),
                HidDecoder::Map(m) => {
                    let sm = m.summary();
                    let mut e = String::new();
                    let _ = write!(
                        e,
                        " reports {} ids {} max {} ptr {}",
                        sm.0,
                        u8::from(sm.1),
                        sm.2,
                        u8::from(sm.4)
                    );
                    let mut ls = Vec::new();
                    for i in 0..m.map_len() {
                        if let Some(l) = m.map_get(i) {
                            ls.push(layout_text(l));
                        }
                    }
                    ("map", e, ls)
                }
            };
            let mut s = String::new();
            let _ = write!(
                s,
                "[hidd] ep #{} s{} i{} e{:02x} d{} mps {} int {} trb {} {} mouse {}{} desc {}/{} B",
                ep.ctrl,
                ep.slot_id,
                ep.interface,
                ep.ep_addr,
                ep.ep_dci,
                ep.mps,
                ep.interval,
                ep.trb_len(),
                kind,
                u8::from(ep.mouse),
                extra,
                ep.desc_len,
                ep.desc_declared
            );
            out.push(s);
            for (i, l) in layouts.iter().enumerate() {
                let mut s = String::new();
                let _ = write!(
                    s,
                    "[hidd] lay i{} e{:02x} r{}: {}",
                    ep.interface, ep.ep_addr, i, l
                );
                out.push(s);
            }
            // Raw descriptor hex where the decoder has no parsed layout
            // (boot mouse) and for small pointer maps; larger maps are already
            // summarised by their layout lines.
            let show_desc =
                kind == "boot-mouse" || (kind == "map" && ep.mouse && ep.desc_len <= 80);
            if show_desc {
                let desc = &ep.desc_buf[..ep.desc_len as usize];
                let mut off = 0usize;
                while off < desc.len() {
                    let n = (desc.len() - off).min(32);
                    let mut hex = [0u8; 96];
                    let pos = hex_text(&desc[off..off + n], &mut hex);
                    let text = core::str::from_utf8(&hex[..pos]).unwrap_or("?");
                    let mut s = String::new();
                    let _ = write!(
                        s,
                        "[hidd] dsc i{} e{:02x} @{}: {}",
                        ep.interface, ep.ep_addr, off, text
                    );
                    out.push(s);
                    off += n;
                }
            }
        }
        for sk in c.skipped_hid.iter() {
            let mut s = String::new();
            let _ = write!(
                s,
                "[hidd] skip #{} s{} i{} e{:02x} mps {} int {} desc {}/{}: {}",
                sk.ctrl,
                sk.slot_id,
                sk.interface,
                sk.ep_addr,
                sk.mps,
                sk.interval,
                sk.desc.len(),
                sk.report_len,
                sk.reason
            );
            out.push(s);
            let desc = &sk.desc[..sk.desc.len().min(128)];
            let mut off = 0usize;
            while off < desc.len() {
                let n = (desc.len() - off).min(32);
                let mut hex = [0u8; 96];
                let pos = hex_text(&desc[off..off + n], &mut hex);
                let text = core::str::from_utf8(&hex[..pos]).unwrap_or("?");
                let mut s = String::new();
                let _ = write!(
                    s,
                    "[hidd] skd i{} e{:02x} @{}: {}",
                    sk.interface, sk.ep_addr, off, text
                );
                out.push(s);
                off += n;
            }
        }
    }
    out.push(String::from(
        "[hidd] now move the mouse and click L / R / M; [hidd] raw lines follow",
    ));
    for line in out.iter() {
        kprintln!("{}", line);
    }
}
