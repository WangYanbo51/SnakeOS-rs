//! Normalize split HID interfaces before queuing events.

use super::{push_event, InputEvent};

/// One instance per USB device, shared by all its HID interfaces. Some
/// virtual mice report absolute position and relative buttons separately.
/// A relative report on a different device must never override a tablet.
#[derive(Clone, Copy, Default)]
pub(crate) struct UsbPointer {
    relative_buttons: Option<u8>,
}

impl UsbPointer {
    pub(crate) fn submit(&mut self, mut event: InputEvent) {
        match &mut event {
            InputEvent::Mouse(m) => self.relative_buttons = Some(m.buttons),
            InputEvent::PointerAbs(a) => {
                if let Some(buttons) = self.relative_buttons {
                    a.buttons = buttons;
                }
            }
            InputEvent::Key(_) => {}
        }
        push_event(event);
    }
}
