//! Input self-test: event ring, PS/2 decoders and USB HID report decoders.

use super::ps2::{Ps2Decoder, Ps2MouseDecoder};
use super::ring::{reset_ring, QUEUE_CAPACITY, RING};
use super::*;
use crate::arch::cpu;
use crate::error::{Error, Result};
use crate::kprintln;

/// Self-test for the event ring, the PS/2 decoder and the USB HID boot
/// report decoders. Interrupts are disabled across the check so the IRQ1
/// producer cannot interleave; the ring is left empty afterwards. Logs one
/// line on success.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    let was_enabled = cpu::irq_save();
    let result = selftest_inner();
    reset_ring();
    cpu::irq_restore(was_enabled);
    result?;
    kprintln!(
        "[kernel] input: event queue ok (63 entries, full drops newest, FIFO, press/release, ps2/usb sources)"
    );
    kprintln!(
        "[kernel] input: HID boot report decoders ok (keyboard 6-key diff, WASD/arrows, mouse signed dx/dy + buttons, generic relative/absolute pointer layout, composite report-ID keyboard+pointer map)"
    );
    kprintln!(
        "[kernel] input: PS/2 mouse decoder ok (3-byte packets, 9-bit signed deltas, Y inverted, resync, overflow drop)"
    );
    crate::report!("input.selftest", "ok");
    crate::report!("input.hid", "ok");
    crate::report!("input.queue_capacity", "{}", QUEUE_CAPACITY);
    Ok(())
}

#[cfg(feature = "selftest")]
fn selftest_inner() -> Result<()> {
    reset_ring();

    // 1. FIFO order and full event content (press/release/source/mouse).
    let seq = [
        InputEvent::Key(KeyEvent {
            key: Key::Left,
            pressed: true,
            source: Source::Ps2,
        }),
        InputEvent::Key(KeyEvent {
            key: Key::Left,
            pressed: false,
            source: Source::Ps2,
        }),
        InputEvent::Key(KeyEvent {
            key: Key::Right,
            pressed: true,
            source: Source::Usb,
        }),
        InputEvent::Mouse(MouseEvent {
            dx: 3,
            dy: -2,
            buttons: 0x1,
            source: Source::Usb,
        }),
    ];
    for ev in seq {
        push_event(ev);
    }
    for ev in seq {
        if pop() != Some(ev) {
            return Err(Error::corrupt("input selftest: FIFO order/content mismatch"));
        }
    }
    if pop().is_some() {
        return Err(Error::corrupt("input selftest: queue not empty after draining"));
    }

    // 2. PS/2 set-1 decoder: make/break for WASD and 0xE0-prefixed arrows.
    let mut dec = Ps2Decoder::new();
    let cases: [(u8, Option<(Key, bool)>); 18] = [
        (0xE0, None),
        (0x4B, Some((Key::Left, true))),
        (0xE0, None),
        (0xCB, Some((Key::Left, false))),
        (0xE0, None),
        (0x48, Some((Key::Up, true))),
        (0xE0, None),
        (0xC8, Some((Key::Up, false))),
        (0x1E, Some((Key::A, true))),   // A
        (0x9E, Some((Key::A, false))),  // A release
        (0x11, Some((Key::W, true))),   // W
        (0x9F, Some((Key::S, false))),  // S release
        (0x20, Some((Key::D, true))),   // D
        (0x02, Some((Key::Digit1, true))), // 1
        (0x1C, Some((Key::Enter, true))),  // Enter
        (0xE0, None),
        (0x5E, None), // unmapped extended key
        (0x1D, None), // unmapped control key
    ];
    for &(byte, want) in cases.iter() {
        if dec.feed(byte) != want {
            return Err(Error::corrupt("input selftest: PS/2 decode mismatch"));
        }
    }

    // 3. Capacity: 63 events fit (no drops), further events are dropped
    //    (newest), and the oldest 63 stay in FIFO order.
    for _ in 0..QUEUE_CAPACITY {
        push_event(InputEvent::Key(KeyEvent {
            key: Key::Up,
            pressed: true,
            source: Source::Ps2,
        }));
    }
    {
        let r = RING.lock();
        if r.dropped != 0 {
            return Err(Error::corrupt("input selftest: capacity smaller than QUEUE_LEN - 1"));
        }
    }
    push_event(InputEvent::Key(KeyEvent {
        key: Key::Down,
        pressed: true,
        source: Source::Usb,
    }));
    push_event(InputEvent::Key(KeyEvent {
        key: Key::Down,
        pressed: true,
        source: Source::Usb,
    }));
    {
        let r = RING.lock();
        if r.dropped != 2 {
            return Err(Error::corrupt("input selftest: full ring did not drop newest events"));
        }
    }
    let mut count = 0usize;
    while let Some(ev) = pop() {
        match ev {
            InputEvent::Key(k) if k.key == Key::Up && k.pressed && k.source == Source::Ps2 => {}
            _ => return Err(Error::corrupt("input selftest: FIFO corrupted while full")),
        }
        count += 1;
    }
    if count != QUEUE_CAPACITY {
        return Err(Error::corrupt("input selftest: drained count mismatch"));
    }

    // 4. USB HID boot report decoders (stage 5d): keyboard make/break diff
    //    over the six keycode slots and mouse signed deltas / buttons.
    let usb_key = |key: Key, pressed: bool| KeyEvent {
        key,
        pressed,
        source: Source::Usb,
    };
    let mut kbd = HidKeyboardDecoder::new();
    let mut out = [usb_key(Key::Up, false); HID_MAX_KEY_EVENTS];

    // W + Right arrow pressed together -> two presses in one report.
    let n = kbd.feed(&[0, 0, 0x1A, 0x4F, 0, 0, 0, 0], &mut out);
    if n != 2 || out[0] != usb_key(Key::W, true) || out[1] != usb_key(Key::Right, true) {
        return Err(Error::corrupt("input selftest: HID keyboard press decode mismatch"));
    }
    // Same report again: a held key must not repeat.
    if kbd.feed(&[0, 0, 0x1A, 0x4F, 0, 0, 0, 0], &mut out) != 0 {
        return Err(Error::corrupt("input selftest: HID keyboard repeated a held key"));
    }
    // W released and Right arrow released, A pressed, unmapped Print Screen
    // (0x46) pressed -> releases come first (in previous-slot order), then the
    // press.
    let n = kbd.feed(&[0, 0, 0x04, 0x46, 0, 0, 0, 0], &mut out);
    if n != 3
        || out[0] != usb_key(Key::W, false)
        || out[1] != usb_key(Key::Right, false)
        || out[2] != usb_key(Key::A, true)
    {
        return Err(Error::corrupt("input selftest: HID keyboard rollover mismatch"));
    }
    // All released: only the mapped A emits a release; the unmapped key is
    // ignored but still tracked.
    let n = kbd.feed(&[0, 0, 0, 0, 0, 0, 0, 0], &mut out);
    if n != 1 || out[0] != usb_key(Key::A, false) {
        return Err(Error::corrupt("input selftest: HID keyboard release mismatch"));
    }
    // S + D -> S + D; Down arrow + Left arrow next -> four events
    // (releases first, then presses).
    let n = kbd.feed(&[0, 0, 0x16, 0x07, 0, 0, 0, 0], &mut out);
    if n != 2 || out[0] != usb_key(Key::S, true) || out[1] != usb_key(Key::D, true) {
        return Err(Error::corrupt("input selftest: HID WASD decode mismatch"));
    }
    let n = kbd.feed(&[0, 0, 0x51, 0x50, 0, 0, 0, 0], &mut out);
    if n != 4
        || out[0] != usb_key(Key::S, false)
        || out[1] != usb_key(Key::D, false)
        || out[2] != usb_key(Key::Down, true)
        || out[3] != usb_key(Key::Left, true)
    {
        return Err(Error::corrupt("input selftest: HID arrow decode mismatch"));
    }
    // Short report is ignored and leaves the decoder state untouched.
    if kbd.feed(&[0, 0, 0x51], &mut out) != 0 {
        return Err(Error::corrupt("input selftest: HID short keyboard report accepted"));
    }

    let mut mouse = HidMouseDecoder::new();
    let want = MouseEvent {
        dx: 5,
        dy: -5,
        buttons: 0x1,
        source: Source::Usb,
    };
    if mouse.feed(&[0x01, 0x05, 0xFB]) != Some(want) {
        return Err(Error::corrupt("input selftest: HID mouse delta/button decode mismatch"));
    }
    // No movement and no button change -> no event.
    if mouse.feed(&[0x01, 0x00, 0x00]).is_some() {
        return Err(Error::corrupt("input selftest: HID mouse no-op report produced an event"));
    }
    // Extremes of the signed 8-bit range and a button release.
    let want = MouseEvent {
        dx: -128,
        dy: 127,
        buttons: 0x0,
        source: Source::Usb,
    };
    if mouse.feed(&[0x00, 0x80, 0x7F]) != Some(want) {
        return Err(Error::corrupt("input selftest: HID mouse signed delta mismatch"));
    }
    if mouse.feed(&[0x00]).is_some() {
        return Err(Error::corrupt("input selftest: HID short mouse report accepted"));
    }

    // 5. Generic HID pointer (report-descriptor layout): the two interfaces
    //    of VMware's virtual USB mouse (0e0f:0003). Interface 0 is the
    //    absolute pointer (16 buttons, 16-bit X/Y with logical range
    //    0..=32767); interface 1 is the relative mouse (16 buttons, 16-bit
    //    signed X/Y, wheel, pan). Both descriptors must parse.
    let abs_desc: [u8; 66] = [
        0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29,
        0x10, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x10, 0x81, 0x02, 0x05, 0x01, 0x09, 0x30,
        0x09, 0x31, 0x15, 0x00, 0x27, 0xff, 0x7f, 0x00, 0x00, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02,
        0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, 0x05, 0x0c, 0x0a,
        0x38, 0x02, 0x81, 0x06, 0xc0, 0xc0,
    ];
    let rel_desc: [u8; 65] = [
        0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29,
        0x10, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x10, 0x81, 0x02, 0x05, 0x01, 0x09, 0x30,
        0x09, 0x31, 0x16, 0x01, 0x80, 0x26, 0xff, 0x7f, 0x75, 0x10, 0x95, 0x02, 0x81, 0x06, 0x09,
        0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, 0x05, 0x0c, 0x0a, 0x38,
        0x02, 0x81, 0x06, 0xc0, 0xc0,
    ];
    let abs_layout = match HidPointerLayout::parse(&abs_desc) {
        Some(l) => l,
        None => return Err(Error::corrupt("input selftest: absolute pointer descriptor rejected")),
    };
    if abs_layout.report_len() != 8
        || abs_layout.buttons_bit != 0
        || abs_layout.buttons_count != 16
        || abs_layout.x_bit != 16
        || abs_layout.x_bits != 16
        || abs_layout.x_min != 0
        || abs_layout.x_max != 32767
        || abs_layout.y_bit != 32
        || abs_layout.y_bits != 16
        || abs_layout.y_min != 0
        || abs_layout.y_max != 32767
        || !abs_layout.absolute
    {
        return Err(Error::corrupt("input selftest: absolute pointer layout mismatch"));
    }
    let mut abs = HidPointerDecoder::new(abs_layout);
    // Report captured from VMware's virtual USB mouse: X = 0x46f1 (18161),
    // Y = 0x3d2f (15663), no buttons.
    let want = InputEvent::PointerAbs(AbsPointerEvent {
        x: 0x46f1,
        y: 0x3d2f,
        x_max: 32767,
        y_max: 32767,
        buttons: 0,
        source: Source::Usb,
    });
    if abs.feed(&[0x00, 0x00, 0xf1, 0x46, 0x2f, 0x3d, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: absolute pointer report decode mismatch"));
    }
    // Same position and buttons again -> no event (the device keeps
    // reporting at its polling rate even when the pointer is idle).
    if abs.feed(&[0x00, 0x00, 0xf1, 0x46, 0x2f, 0x3d, 0x00, 0x00]).is_some() {
        return Err(Error::corrupt("input selftest: absolute pointer no-op produced an event"));
    }
    // Same position with the left button pressed -> button-only event.
    let want = InputEvent::PointerAbs(AbsPointerEvent {
        x: 0x46f1,
        y: 0x3d2f,
        x_max: 32767,
        y_max: 32767,
        buttons: 0x1,
        source: Source::Usb,
    });
    if abs.feed(&[0x01, 0x00, 0xf1, 0x46, 0x2f, 0x3d, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: absolute pointer button mismatch"));
    }
    // Out-of-range coordinates clamp to the logical maximum.
    let want = InputEvent::PointerAbs(AbsPointerEvent {
        x: 32767,
        y: 0,
        x_max: 32767,
        y_max: 32767,
        buttons: 0x1,
        source: Source::Usb,
    });
    if abs.feed(&[0x01, 0x00, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: absolute pointer range clamp mismatch"));
    }
    let layout = match HidPointerLayout::parse(&rel_desc) {
        Some(l) => l,
        None => return Err(Error::corrupt("input selftest: relative pointer descriptor rejected")),
    };
    if layout.report_len() != 8
        || layout.buttons_bit != 0
        || layout.buttons_count != 16
        || layout.x_bit != 16
        || layout.x_bits != 16
        || layout.x_min != -32767
        || layout.x_max != 32767
        || layout.y_bit != 32
        || layout.y_bits != 16
        || layout.y_min != -32767
        || layout.y_max != 32767
        || layout.absolute
    {
        return Err(Error::corrupt("input selftest: pointer layout mismatch"));
    }
    let mut ptr = HidPointerDecoder::new(layout);
    // buttons = 0x0001, dx = +5, dy = -5, wheel = 0, pan = 0
    let want = InputEvent::Mouse(MouseEvent {
        dx: 5,
        dy: -5,
        buttons: 0x1,
        source: Source::Usb,
    });
    if ptr.feed(&[0x01, 0x00, 0x05, 0x00, 0xfb, 0xff, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: pointer report decode mismatch"));
    }
    // No motion and no button change -> no event.
    if ptr.feed(&[0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]).is_some() {
        return Err(Error::corrupt("input selftest: pointer no-op report produced an event"));
    }
    // 16-bit extremes: dx = -32767, dy = +32767, left button released,
    // right button (bit 1) pressed.
    let want = InputEvent::Mouse(MouseEvent {
        dx: -32767,
        dy: 32767,
        buttons: 0x2,
        source: Source::Usb,
    });
    if ptr.feed(&[0x02, 0x00, 0x01, 0x80, 0xff, 0x7f, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: pointer 16-bit delta mismatch"));
    }
    if ptr.feed(&[0x00, 0x00, 0x01, 0x80, 0xff, 0x7f]).is_some() {
        return Err(Error::corrupt("input selftest: short pointer report accepted"));
    }

    // 5b. Composite keyboard + mouse report descriptor with report IDs
    //     (e.g. a gaming keyboard whose macro keys report as a mouse):
    //     report ID 1 = keyboard collection, report ID 2 = mouse collection
    //     on the same interface. The map parser must find both collections
    //     and the decoder must dispatch by report ID.
    let combo_desc: [u8; 111] = [
        0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15,
        0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01,
        0x95, 0x05, 0x75, 0x01, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06, 0x75,
        0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xc0, 0x05,
        0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01,
        0x29, 0x03, 0x15, 0x00, 0x25, 0x01, 0x95, 0x03, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75,
        0x05, 0x81, 0x03, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08,
        0x95, 0x02, 0x81, 0x06, 0xc0, 0xc0,
    ];
    let combo = match HidReportMap::parse(&combo_desc) {
        Some(m) => m,
        None => return Err(Error::corrupt("input selftest: composite descriptor rejected")),
    };
    if combo.len() != 2
        || !combo.has_keyboard()
        || !combo.has_pointer()
        || !combo.uses_report_ids()
        || combo.max_report_len() != 9
    {
        return Err(Error::corrupt("input selftest: composite report map mismatch"));
    }
    let mut combo_dec = HidMapDecoder::new(combo);
    if combo_dec.summary() != (2, true, 9, true, true)
        || !combo_dec.is_pointer_report(&[0x02, 0x01, 0x05, 0xfb])
        || combo_dec.is_pointer_report(&[0x01, 0x00, 0x00, 0x1a, 0x04, 0, 0, 0, 0])
    {
        return Err(Error::corrupt("input selftest: composite map diagnostics mismatch"));
    }
    let mut kout = [usb_key(Key::Up, false); HID_MAX_KEY_EVENTS];
    // Report ID 1: modifier 0, reserved 0, W (0x1A) + A (0x04).
    let (n, ptr) = combo_dec.feed(&[0x01, 0x00, 0x00, 0x1a, 0x04, 0, 0, 0, 0], &mut kout);
    if n != 2
        || ptr.is_some()
        || kout[0] != usb_key(Key::W, true)
        || kout[1] != usb_key(Key::A, true)
    {
        return Err(Error::corrupt("input selftest: composite keyboard decode mismatch"));
    }
    // Same report again: held keys do not repeat.
    if combo_dec.feed(&[0x01, 0x00, 0x00, 0x1a, 0x04, 0, 0, 0, 0], &mut kout).0 != 0 {
        return Err(Error::corrupt("input selftest: composite keyboard repeated a key"));
    }
    // Release both keys.
    let (n, ptr) = combo_dec.feed(&[0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0], &mut kout);
    if n != 2
        || ptr.is_some()
        || kout[0] != usb_key(Key::W, false)
        || kout[1] != usb_key(Key::A, false)
    {
        return Err(Error::corrupt("input selftest: composite keyboard release mismatch"));
    }
    // Report ID 2: left button, dx = +5, dy = -5.
    let (n, ptr) = combo_dec.feed(&[0x02, 0x01, 0x05, 0xfb], &mut kout);
    let want = InputEvent::Mouse(MouseEvent {
        dx: 5,
        dy: -5,
        buttons: 0x1,
        source: Source::Usb,
    });
    if n != 0 || ptr != Some(want) {
        return Err(Error::corrupt("input selftest: composite pointer decode mismatch"));
    }
    // No-op mouse report and an unknown report ID produce nothing.
    if combo_dec.feed(&[0x02, 0x01, 0x00, 0x00], &mut kout).1.is_some() {
        return Err(Error::corrupt("input selftest: composite pointer no-op produced an event"));
    }
    if combo_dec.feed(&[0x03, 0x01, 0x05, 0xfb], &mut kout) != (0, None) {
        return Err(Error::corrupt("input selftest: unknown report ID accepted"));
    }
    // A single generic keyboard descriptor (no report ID) also parses.
    let kbd_desc: [u8; 45] = [
        0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25,
        0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x06,
        0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xc0,
    ];
    let kbd_map = match HidReportMap::parse(&kbd_desc) {
        Some(m) => m,
        None => return Err(Error::corrupt("input selftest: generic keyboard descriptor rejected")),
    };
    if kbd_map.len() != 1 || !kbd_map.has_keyboard() || kbd_map.has_pointer()
        || kbd_map.uses_report_ids() || kbd_map.max_report_len() != 8
    {
        return Err(Error::corrupt("input selftest: generic keyboard map mismatch"));
    }
    let mut kbd_map_dec = HidMapDecoder::new(kbd_map);
    let (n, ptr) = kbd_map_dec.feed(&[0x00, 0x00, 0x16, 0x07, 0, 0, 0, 0], &mut kout);
    if n != 2
        || ptr.is_some()
        || kout[0] != usb_key(Key::S, true)
        || kout[1] != usb_key(Key::D, true)
    {
        return Err(Error::corrupt("input selftest: generic keyboard decode mismatch"));
    }

    // 6. PS/2 mouse 3-byte packets: 9-bit signed deltas, Y inverted to
    //    screen coordinates, buttons, resync on a missing bit-3 marker and
    //    overflow packets dropped.
    let mut ps2m = Ps2MouseDecoder::new();
    if ps2m.feed(0x08).is_some() || ps2m.feed(0x05).is_some() {
        return Err(Error::corrupt("input selftest: PS/2 mouse packet ended early"));
    }
    let want = MouseEvent {
        dx: 5,
        dy: -3,
        buttons: 0,
        source: Source::Ps2,
    };
    if ps2m.feed(0x03) != Some(want) {
        return Err(Error::corrupt("input selftest: PS/2 mouse delta decode mismatch"));
    }
    // Left button + negative dx/dy (sign bits 0x10/0x20): dx = -5, dy = +5.
    let want = MouseEvent {
        dx: -5,
        dy: 5,
        buttons: 0x1,
        source: Source::Ps2,
    };
    if ps2m.feed(0x39).is_some()
        || ps2m.feed(0xFB).is_some()
        || ps2m.feed(0xFB) != Some(want)
    {
        return Err(Error::corrupt("input selftest: PS/2 mouse signed/button mismatch"));
    }
    // Same position and buttons again -> no event.
    if ps2m.feed(0x09).is_some() || ps2m.feed(0x00).is_some() || ps2m.feed(0x00).is_some() {
        return Err(Error::corrupt("input selftest: PS/2 mouse no-op produced an event"));
    }
    // Stray byte without the bit-3 marker is dropped; the next packet parses.
    let mut resync = Ps2MouseDecoder::new();
    if resync.feed(0x00).is_some()
        || resync.feed(0x08).is_some()
        || resync.feed(0x04).is_some()
    {
        return Err(Error::corrupt("input selftest: PS/2 mouse resync state wrong"));
    }
    let want = MouseEvent {
        dx: 4,
        dy: -2,
        buttons: 0,
        source: Source::Ps2,
    };
    if resync.feed(0x02) != Some(want) {
        return Err(Error::corrupt("input selftest: PS/2 mouse resync decode mismatch"));
    }
    // Overflow packet (flags bit 6) is dropped.
    let mut ovf = Ps2MouseDecoder::new();
    if ovf.feed(0x48).is_some() || ovf.feed(0x05).is_some() || ovf.feed(0x05).is_some() {
        return Err(Error::corrupt("input selftest: PS/2 mouse overflow accepted"));
    }
    Ok(())
}
