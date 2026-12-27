import os
import sys
import threading
import time
from contextlib import contextmanager

from .keyboard import KeyDecoder


TTY_START = b"\0SnakeOS-TTY\x01"


class SerialRelay:
    """Mirror new bytes from the QEMU serial log to the terminal as they land."""

    POLL_INTERVAL = 0.002

    def __init__(self, path, out):
        self.path = path
        self.out = out
        self.offset = 0
        self.prefix = b""
        self.lock = threading.Lock()
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self._run, daemon=True)

    def start(self):
        self.thread.start()

    def _payload(self, chunk):
        # Console writes filter NUL. The kernel emits one before reset so
        # firmware stays hidden until the next boot's handoff, even in one read.
        while chunk:
            if self.prefix is not None:
                before, marker, chunk = (self.prefix + chunk).partition(TTY_START)
                if not marker:
                    self.prefix = before[-(len(TTY_START) - 1):]
                    return
                self.prefix = None
            payload, stop, chunk = chunk.partition(b"\0")
            if stop:
                self.prefix = b""
            if payload:
                yield payload

    def _drain(self, source):
        """Read bytes appended since the last drain; False = reopen handle."""
        try:
            size = os.fstat(source.fileno()).st_size
        except OSError:
            return False
        if size < self.offset:
            self.offset = 0
            self.prefix = b""
        if size > self.offset:
            try:
                source.seek(self.offset)
                chunk = source.read(size - self.offset)
            except OSError:
                return False
            if chunk:
                self.offset += len(chunk)
                try:
                    with self.lock:
                        for payload in self._payload(chunk):
                            self.out.write(payload)
                            self.out.flush()
                except (OSError, ValueError):
                    self.stop.set()
        return True

    def _run(self):
        # Keep one unbuffered handle open across polls (no per-poll open/close
        # on Windows) and poll every 2ms instead of 20ms so bursts appear at
        # once. Event.wait wakes immediately on close().
        source = None
        try:
            while not self.stop.is_set():
                if source is None:
                    try:
                        source = open(self.path, "rb", buffering=0)
                    except OSError:
                        self.stop.wait(0.02)
                        continue
                if not self._drain(source):
                    source.close()
                    source = None
                    continue
                self.stop.wait(self.POLL_INTERVAL)
            if source is None:
                try:
                    source = open(self.path, "rb", buffering=0)
                except OSError:
                    source = None
            if source is not None:
                self._drain(source)
        finally:
            if source is not None:
                source.close()

    def close(self):
        self.stop.set()
        self.thread.join(timeout=2)


@contextmanager
def host_console(enabled):
    """Own host console state only for the duration of the interactive run."""
    interrupt = threading.Event()
    if not enabled or os.name != "nt" or not sys.stdin.isatty():
        yield interrupt
        return
    import ctypes
    from ctypes import wintypes
    import signal

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.GetStdHandle.argtypes = [wintypes.DWORD]
    kernel.GetStdHandle.restype = wintypes.HANDLE
    kernel.GetConsoleMode.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
    kernel.GetConsoleMode.restype = wintypes.BOOL
    kernel.SetConsoleMode.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.SetConsoleMode.restype = wintypes.BOOL
    handle = kernel.GetStdHandle(-10)
    saved = wintypes.DWORD()
    processed = 0x0001
    changed = False
    # Python runs signal handlers in the main thread, not the input worker.
    previous = signal.signal(signal.SIGINT, lambda *_: interrupt.set())
    try:
        if kernel.GetConsoleMode(handle, ctypes.byref(saved)) and saved.value & processed:
            changed = kernel.SetConsoleMode(handle, saved.value & ~processed)
        yield interrupt
    finally:
        if changed and not kernel.SetConsoleMode(handle, saved.value):
            print("[run] could not restore console input mode", file=sys.stderr)
        signal.signal(signal.SIGINT, previous)


class SerialInput:
    """Forward terminal keys to the guest keyboard via the QEMU monitor.

    The kernel's serial TTY is output-only today, so typed keys cannot travel over
    the UART; HMP sendkey injects the same PS/2 key events as the SDL window
    and the automated tests. ASCII only, US layout (matches the kernel map).
    Ctrl+C goes to the guest; Ctrl-] closes QEMU.
    """

    def __init__(self, mon, interrupt):
        self.interrupt = interrupt
        self.quit_requested = False
        self.error = None
        self.mon = mon
        self.stop = threading.Event()
        self.decoder = KeyDecoder()
        self.thread = threading.Thread(target=self._run, daemon=True)

    def start(self):
        self.thread.start()

    def close(self):
        self.stop.set()
        if self.thread.is_alive():
            self.thread.join(timeout=2.5)

    def _key(self, keys):
        for key in keys:
            if self.stop.is_set():
                return
            try:
                self.mon.send_key(key)
            except OSError as exc:
                self.error = exc
                self.stop.set()
                return
            self.stop.wait(0.045)

    def _feed(self, b):
        for key in self.decoder.feed(b, time.monotonic()):
            self._key([key])

    def _quit(self):
        print("\n[run] serial-stdio: closing QEMU", flush=True)
        self.quit_requested = True
        self.mon.quit()
        self.stop.set()

    def _run(self):
        if os.name == "nt":
            try:
                import msvcrt
            except ImportError:
                msvcrt = None
            if msvcrt is not None and sys.stdin.isatty():
                self._windows_console(msvcrt)
                return
        elif sys.stdin.isatty():
            if self._posix_terminal():
                return
        self._pipe_bytes()

    def _windows_console(self, msvcrt):
        scan = {
            "H": "up", "P": "down", "K": "left", "M": "right",
            "G": "home", "O": "end", "R": "insert", "S": "delete",
            "I": "pgup", "Q": "pgdn",
        }
        while not self.stop.is_set():
            for key in self.decoder.tick(time.monotonic()):
                self._key([key])
            try:
                if self.interrupt.is_set():
                    self.interrupt.clear()
                    self._feed(3)
                if not msvcrt.kbhit():
                    time.sleep(0.01)
                    continue
                ch = msvcrt.getwch()
                if ch in ("\x00", "\xe0"):
                    key = scan.get(msvcrt.getwch())
                    if key:
                        self._key([key])
                    continue
            except (OSError, EOFError):
                return
            if ch == "\x1d":
                self._quit()
                return
            for b in ch.encode("utf-8", "ignore"):
                if b < 0x80:
                    self._feed(b)

    def _posix_terminal(self):
        import select
        import termios
        fd = sys.stdin.fileno()
        saved = termios.tcgetattr(fd)
        try:
            raw = termios.tcgetattr(fd)
            raw[0] &= ~(termios.IXON | termios.ICRNL | termios.INLCR | termios.IGNCR)
            raw[3] &= ~(termios.ICANON | termios.ECHO | termios.ISIG | termios.IEXTEN)
            raw[6][termios.VMIN] = 1
            raw[6][termios.VTIME] = 0
            termios.tcsetattr(fd, termios.TCSADRAIN, raw)
            while not self.stop.is_set():
                for key in self.decoder.tick(time.monotonic()):
                    self._key([key])
                ready, _, _ = select.select([fd], [], [], 0.02)
                if not ready:
                    continue
                data = os.read(fd, 8)
                if not data:
                    return True
                for b in data:
                    if b == 0x1D:
                        self._quit()
                        return True
                    if b < 0x80:
                        self._feed(b)
            return True
        finally:
            termios.tcsetattr(fd, termios.TCSADRAIN, saved)

    def _pipe_bytes(self):
        fd = sys.stdin.fileno()
        cr = False
        while not self.stop.is_set():
            try:
                byte = os.read(fd, 1)
            except (OSError, ValueError):
                return
            if not byte:
                return
            b = byte[0]
            if cr and b == 10:
                cr = False
                continue
            cr = b == 13
            if b == 0x1D:
                self._quit()
                return
            for key in self.decoder.tick(time.monotonic()):
                self._key([key])
            if b < 0x80:
                self._feed(b)
