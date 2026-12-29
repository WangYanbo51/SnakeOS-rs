//! Console and raw input share a pump. Never park while holding a queue.
use super::{fd::IoError, framebuffer};
use crate::{
    fs::vfs::Device,
    input::{self, Source},
    mm::address_space::AddressSpace,
    task::{process, sync::Mutex},
};
use snake_logic::console::{viewport::View, Keyboard};
use snake_user_abi::{errno::EAGAIN, types::*};

struct Queue<const W: usize, const N: usize> {
    data: [[u8; W]; N],
    head: usize,
    count: usize,
}

impl<const W: usize, const N: usize> Queue<W, N> {
    const fn new() -> Self {
        Self {
            data: [[0; W]; N],
            head: 0,
            count: 0,
        }
    }

    fn push(&mut self, record: [u8; W]) {
        if self.count < N {
            self.data[(self.head + self.count) % N] = record;
            self.count += 1;
        }
    }

    fn deliver(&mut self, space: &mut AddressSpace, addr: u64, len: u64) -> Result<usize, IoError> {
        let mut done = 0;
        while self.count != 0 && (done + W) as u64 <= len {
            if let Err(e) = space.write_record(addr + done as u64, &self.data[self.head]) {
                if done == 0 {
                    return Err(IoError::UserCopy(e));
                }
                break;
            }
            done += W;
            self.head = (self.head + 1) % N;
            self.count -= 1;
        }
        Ok(done)
    }
}

struct Streams {
    grabbed: bool,
    keys: Keyboard,
    buttons: [u8; 2],
    active: usize,
    enabled: usize,
    console: [Queue<1, 256>; TTY_COUNT],
    events: [Queue<24, 128>; TTY_COUNT],
}

impl Streams {
    const fn new() -> Self {
        Self {
            grabbed: false,
            keys: Keyboard::new(),
            buttons: [0; 2],
            active: 0,
            enabled: 1,
            console: [const { Queue::new() }; TTY_COUNT],
            events: [const { Queue::new() }; TTY_COUNT],
        }
    }

    fn event(&mut self, source: Source, kind: u32, code: u32, value: i32, max: i32) {
        let source = match source {
            Source::Usb => SRC_USB,
            Source::Ps2 => SRC_PS2,
        };
        let mut record = [0; 24];
        for (dst, word) in record.as_chunks_mut::<4>().0.iter_mut().zip([
            kind,
            code,
            value as u32,
            0,
            max as u32,
            source,
        ]) {
            dst.copy_from_slice(&word.to_le_bytes());
        }
        self.events[self.active].push(record);
    }

    fn buttons(&mut self, source: Source, next: u8) {
        let old = core::mem::replace(&mut self.buttons[usize::from(source == Source::Usb)], next);
        for (bit, code) in [(1, BTN_LEFT), (2, BTN_RIGHT), (4, BTN_MIDDLE)] {
            if (old ^ next) & bit != 0 {
                self.event(source, EV_BUTTON, code, i32::from(next & bit != 0), 0);
            }
        }
    }

    fn feed(&mut self, ev: input::InputEvent) {
        match ev {
            input::InputEvent::Key(k) => {
                let mut seq = [0; 4];
                let n = self.keys.translate(k, &mut seq);
                if !self.grabbed {
                    if let Some(view) = self.keys.shortcut(k.key) {
                        if !matches!(view, View::Select(i) if i >= self.enabled) {
                            if !k.pressed {
                                return;
                            }
                            if framebuffer::view(view) {
                                if let View::Select(i) = view {
                                    self.active = i;
                                }
                                return;
                            }
                        }
                    }
                    if n == 1
                        && matches!(seq[0], 3 | 26)
                        && process::terminal_signal(self.active, seq[0])
                    {
                        return;
                    }
                    if n != 0 {
                        framebuffer::view(View::Live);
                    }
                }
                self.event(
                    k.source,
                    EV_KEY,
                    input::key_hid_usage(k.key) as u32,
                    i32::from(k.pressed),
                    0,
                );
                let queue = &mut self.console[self.active];
                // On overflow drop a complete sequence, never half an escape.
                if !self.grabbed && queue.count + n <= queue.data.len() {
                    for &byte in &seq[..n] {
                        queue.push([byte]);
                    }
                }
            }
            input::InputEvent::Mouse(m) => {
                self.buttons(m.source, m.buttons);
                for (code, v) in [(REL_X, m.dx), (REL_Y, m.dy)] {
                    if v != 0 {
                        self.event(m.source, EV_REL, code, v.into(), 0);
                    }
                }
            }
            input::InputEvent::PointerAbs(m) => {
                self.buttons(m.source, m.buttons);
                self.event(m.source, EV_ABS, ABS_X, m.x, m.x_max);
                self.event(m.source, EV_ABS, ABS_Y, m.y, m.y_max);
            }
        }
    }
}

static STREAMS: Mutex<Streams> = Mutex::new(Streams::new());

pub(super) fn enable(index: usize) {
    let mut streams = STREAMS.lock();
    streams.enabled = streams.enabled.max(index + 1);
}

/// Clear the previous session's typeahead and raw key reports on this VT only.
pub(super) fn flush_input(terminal: usize, poll: fn()) {
    let mut streams = STREAMS.lock();
    pump(&mut streams, poll);
    streams.events[terminal] = Queue::new();
    streams.console[terminal] = Queue::new();
}

pub(super) fn reset() {
    let mut streams = STREAMS.lock();
    if streams.active != 0 {
        framebuffer::view(View::Select(0));
    }
    framebuffer::view(View::Live);
    streams.active = 0;
    streams.enabled = 1;
    for queue in &mut streams.events {
        queue.count = 0;
    }
    for queue in &mut streams.console {
        queue.count = 0;
    }
}

pub(super) fn acquire_display(index: usize) -> Result<framebuffer::Lease, snake_user_abi::Errno> {
    let streams = STREAMS.lock();
    if streams.active != index {
        return Err(snake_user_abi::errno::EBUSY);
    }
    let lease = framebuffer::Lease::acquire();
    drop(streams);
    lease
}

fn pump(streams: &mut Streams, poll: fn()) {
    poll();
    for _ in 0..64 {
        // An absolute report can produce three button changes and two axes.
        if streams.grabbed
            && streams.events[streams.active].count + 5 > streams.events[streams.active].data.len()
        {
            break;
        }
        let Some(ev) = input::pop() else { break };
        streams.feed(ev);
    }
}

/// Clear stale raw events at both boundaries. Continue translating modifiers
/// during a grab, but never enqueue the application's keystrokes on the TTY.
pub(super) struct Grab(fn());

impl Grab {
    pub(super) fn acquire(poll: fn(), terminal: usize) -> Result<Self, snake_user_abi::Errno> {
        let mut streams = STREAMS.lock();
        if streams.grabbed {
            return Err(snake_user_abi::errno::EBUSY);
        }
        pump(&mut streams, poll);
        if streams.active != terminal {
            return Err(snake_user_abi::errno::EBUSY);
        }
        streams.events[terminal].count = 0;
        streams.grabbed = true;
        Ok(Self(poll))
    }
}

impl Drop for Grab {
    fn drop(&mut self) {
        let mut streams = STREAMS.lock();
        // Discard every queued report (up to 63, at most five events each)
        // without backpressure or console delivery while detaching.
        (self.0)();
        for _ in 0..64 {
            let Some(ev) = input::pop() else { break };
            streams.feed(ev);
        }
        let active = streams.active;
        streams.events[active].count = 0;
        streams.grabbed = false;
    }
}

pub(super) struct Reader<'a> {
    pub mode: u32,
    pub output: super::Output,
    pub line: &'a core::cell::RefCell<snake_logic::console::line::Line>,
    pub poll: fn(),
    pub owner: bool,
    pub terminal: usize,
}

impl Reader<'_> {
    fn echo(&self, bytes: &[u8]) {
        if self.mode & TTY_ECHO != 0 {
            (self.output)(self.terminal, bytes);
        }
    }
    // None means not ready. Some(0) is a consumed canonical EOF.
    fn read_console(
        &self,
        queue: &mut Queue<1, 256>,
        space: &mut AddressSpace,
        addr: u64,
        limit: u64,
    ) -> Result<Option<usize>, IoError> {
        if self.mode & TTY_ICANON != 0 {
            if !self.canonical(queue) {
                return Ok(None);
            }
            let mut line = self.line.borrow_mut();
            let n = line.remaining().len().min(limit as usize);
            let done = if n == 0 {
                0
            } else {
                space
                    .copy_to_user(addr, &line.remaining()[..n])
                    .map_err(IoError::UserCopy)?
            };
            line.consume(done);
            return Ok(Some(done));
        }
        let start = queue.head;
        let done = queue.deliver(space, addr, limit)?;
        if self.mode & TTY_ECHO != 0 {
            for i in 0..done {
                let b = queue.data[(start + i) % queue.data.len()][0];
                if matches!(b, 8..=10 | 13 | 32..=126) {
                    self.echo(&[b]);
                }
            }
        }
        Ok((done != 0).then_some(done))
    }

    fn canonical(&self, queue: &mut Queue<1, 256>) -> bool {
        let mut line = self.line.borrow_mut();
        while !line.ready() && queue.count != 0 {
            let byte = queue.data[queue.head][0];
            queue.head = (queue.head + 1) % queue.data.len();
            queue.count -= 1;
            line.push(byte, |text| self.echo(text));
        }
        line.ready()
    }
}

pub(super) fn ready(pid: i64, device: Device, events: u16, reader: Reader<'_>) -> u16 {
    if device == Device::Null {
        return events & (POLLIN | POLLOUT);
    }
    if device == Device::Framebuffer {
        return 0;
    }
    let mut streams = STREAMS.lock();
    pump(&mut streams, reader.poll);
    if device == Device::Input && streams.grabbed && !reader.owner {
        return 0;
    }
    if !process::foreground_reader(pid) {
        return if device == Device::Console {
            events & POLLOUT
        } else {
            0
        };
    }
    let (count, output) = if device == Device::Input {
        (streams.events[reader.terminal].count, 0)
    } else {
        let queue = &mut streams.console[reader.terminal];
        let count = if reader.mode & TTY_ICANON != 0 && events & POLLIN != 0 {
            usize::from(reader.canonical(queue))
        } else {
            queue.count
        };
        (count, POLLOUT)
    };
    events & (output | if count != 0 { POLLIN } else { 0 })
}

pub(super) fn read(
    pid: i64,
    device: Device,
    nonblocking: bool,
    reader: Reader<'_>,
    space: &mut AddressSpace,
    addr: u64,
    len: u64,
) -> Result<i64, IoError> {
    if device == Device::Null {
        return Ok(0);
    }
    if device == Device::Framebuffer {
        return Err(snake_user_abi::errno::EBADF.into());
    }
    let limit = if device == Device::Input {
        input_read_capacity(len)?
    } else {
        len
    };
    loop {
        if !process::allow_input(pid) {
            return Err(snake_user_abi::errno::EIO.into());
        }
        let done = {
            let mut streams = STREAMS.lock();
            pump(&mut streams, reader.poll);
            if device == Device::Input && streams.grabbed && !reader.owner {
                0
            } else if device == Device::Input {
                streams.events[reader.terminal].deliver(space, addr, limit)?
            } else {
                match reader.read_console(
                    &mut streams.console[reader.terminal],
                    space,
                    addr,
                    limit,
                )? {
                    Some(n) => return Ok(n as i64),
                    None => 0,
                }
            }
        };
        if done != 0 || process::killed(pid) {
            return Ok(done as i64);
        }
        if nonblocking {
            return Err(EAGAIN.into());
        }
        // USB HID and the PS/2 fallback require periodic thread-context polling.
        process::sleep_ms(pid, 10)?;
    }
}

#[cfg(feature = "selftest")]
pub(super) fn selftest(space: &mut AddressSpace) {
    use snake_user_abi::{errno::EFAULT, layout::USER_STACK_TOP as TOP};
    let mut streams = Streams::new();
    streams.feed(input::InputEvent::Key(input::KeyEvent {
        key: input::Key::Left,
        pressed: true,
        source: Source::Usb,
    }));
    let edge = TOP - 12;
    space.write_record(edge, &[42; 12]).unwrap();
    assert!(matches!(
        streams.events[0].deliver(space, edge, 24),
        Err(IoError::UserCopy(EFAULT))
    ));
    let mut bytes = [0; 24];
    assert_eq!(space.copy_from_user(edge, &mut bytes[..12]), Ok(12));
    assert_eq!(&bytes[..12], &[42; 12]);
    assert!(matches!(
        streams.events[0].deliver(space, TOP - 24, 25),
        Ok(24)
    ));
    assert_eq!(space.copy_from_user(TOP - 24, &mut bytes), Ok(24));
    for (raw, word) in bytes
        .as_chunks::<4>()
        .0
        .iter()
        .zip([EV_KEY, KEY_LEFT, 1, 0, 0, SRC_USB])
    {
        assert_eq!(*raw, word.to_le_bytes());
    }
    assert_eq!(streams.events[0].count, 0);
    assert!(matches!(
        streams.console[0].deliver(space, 0, 1),
        Err(IoError::UserCopy(EFAULT))
    ));
    assert!(matches!(
        streams.console[0].deliver(space, TOP - 3, 1),
        Ok(1)
    ));
    assert!(matches!(
        streams.console[0].deliver(space, TOP - 2, 4),
        Ok(2)
    ));
    assert_eq!(space.copy_from_user(TOP - 3, &mut bytes[..3]), Ok(3));
    assert_eq!(&bytes[..3], b"\x1b[D");
    streams.feed(input::InputEvent::Mouse(input::MouseEvent {
        dx: -2,
        dy: 3,
        buttons: 1,
        source: Source::Ps2,
    }));
    assert_eq!(streams.events[0].count, 3);
    crate::report!("user.devices", "ok");
}
