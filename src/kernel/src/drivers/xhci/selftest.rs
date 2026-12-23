//! xHCI protocol-helper self-test (pure, no hardware).

use super::*;

/// Development self-test for the stage 5d protocol helpers (pure, no
/// hardware): endpoint interval exponents and the control setup packets.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    // High speed bInterval 7 -> 2^6 = 64 microframes (8 ms); full speed
    // bInterval 10 -> 80 microframes rounded down to 2^6; low speed 1 -> 8.
    let cases: [(u32, u8, u8); 6] = [
        (3, 7, 6),
        (4, 7, 6),
        (5, 7, 6),
        (1, 10, 6),
        (1, 1, 3),
        (2, 10, 6),
    ];
    for &(speed, b_interval, want) in cases.iter() {
        if interval_exponent(speed, b_interval) != want {
            return Err(Error::internal(
                "xhci selftest: endpoint interval exponent mismatch",
            ));
        }
    }
    if set_configuration_setup(1) != [0x00, 0x09, 0x01, 0, 0, 0, 0, 0] {
        return Err(Error::internal(
            "xhci selftest: SET_CONFIGURATION setup packet mismatch",
        ));
    }
    if hid_class_setup(HID_REQ_SET_IDLE, 0) != [0x21, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00] {
        return Err(Error::internal(
            "xhci selftest: HID SET_IDLE setup packet mismatch",
        ));
    }
    if hid_class_setup(HID_REQ_SET_PROTOCOL, 2) != [0x21, 0x0B, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00]
    {
        return Err(Error::internal(
            "xhci selftest: HID SET_PROTOCOL setup packet mismatch",
        ));
    }
    if hid_class_setup_value(HID_REQ_SET_PROTOCOL, 1, 2)
        != [0x21, 0x0B, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00]
    {
        return Err(Error::internal(
            "xhci selftest: HID SET_PROTOCOL(report) setup packet mismatch",
        ));
    }
    // Slot Context packing: root-port device, full-speed device behind a
    // multi-TT high-speed hub, and a hub slot (Hub bit + Number of Ports).
    let root = DevPath::root(3);
    let d = slot_dwords(&root, 3, false, 0, 1);
    if d[0] != (3 << 20) | (1 << 27) || d[1] != 3 << 16 || d[2] != 0 {
        return Err(Error::internal("xhci selftest: root slot context mismatch"));
    }
    let hub_path = DevPath::root(1);
    let child = hub_path.child(2, 1, true, true);
    if child.route != 1
        || child.root_port != 1
        || child.level != 2
        || child.hub_slot != 2
        || child.hub_port != 1
    {
        return Err(Error::internal("xhci selftest: hub route path mismatch"));
    }
    let d = slot_dwords(&child, 1, false, 0, 3);
    if d[0] != (1 | (1 << 20) | (1 << 25) | (3 << 27))
        || d[1] != (1 << 16)
        || d[2] != (2 | (1 << 8))
    {
        return Err(Error::internal("xhci selftest: TT slot context mismatch"));
    }
    // Child of a full-speed hub: route nibble still set, no TT fields.
    let fs_child = DevPath::root(1).child(2, 1, false, false);
    let d = slot_dwords(&fs_child, 1, false, 0, 3);
    if d[0] != (1 | (1 << 20) | (3 << 27)) || d[2] != 0 {
        return Err(Error::internal(
            "xhci selftest: full-speed hub child slot context mismatch",
        ));
    }
    let d = slot_dwords(&hub_path, 3, true, 4, 1);
    if d[0] != ((3 << 20) | (1 << 26) | (1 << 27)) || d[1] != ((1 << 16) | (4 << 24)) || d[2] != 0 {
        return Err(Error::internal("xhci selftest: hub slot context mismatch"));
    }
    let grandchild = child.child(3, 2, true, true);
    if grandchild.route != 0x21 || grandchild.level != 3 {
        return Err(Error::internal("xhci selftest: nested hub route mismatch"));
    }
    // Hub class request setup packets.
    if hub_port_status_setup(3) != [0xA3, 0x00, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00] {
        return Err(Error::internal(
            "xhci selftest: hub GetPortStatus setup mismatch",
        ));
    }
    if hub_port_feature_setup(true, 2, HUB_FEAT_RESET)
        != [0x23, 0x03, 0x04, 0x00, 0x02, 0x00, 0x00, 0x00]
    {
        return Err(Error::internal(
            "xhci selftest: hub SetPortFeature setup mismatch",
        ));
    }
    if hub_port_feature_setup(false, 1, HUB_FEAT_C_RESET)
        != [0x23, 0x01, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00]
    {
        return Err(Error::internal(
            "xhci selftest: hub ClearPortFeature setup mismatch",
        ));
    }
    kprintln!(
        "[xhci] selftest ok (interval exponents, slot/route/TT packing, hub class packets, SET_CONFIGURATION / HID SET_IDLE / SET_PROTOCOL packets)"
    );
    crate::report!("xhci.selftest", "ok");
    crate::report!("xhci.ep_selftest", "ok");
    Ok(())
}
