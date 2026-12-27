

HMP_KEYS = {
    "\n": "ret",
    "\r": "ret",
    " ": "spc",
    "\t": "tab",
    "|": "shift-backslash",
    "/": "slash",
    ".": "dot",
    "-": "minus",
    "=": "equal",
    "_": "shift-minus",
    "+": "shift-equal",
    ">": "shift-dot",
    "<": "shift-comma",
    "&": "shift-7",
    "*": "shift-8",
    "(": "shift-9",
    ")": "shift-0",
    "!": "shift-1",
    "@": "shift-2",
    "#": "shift-3",
    "$": "shift-4",
    "%": "shift-5",
    "^": "shift-6",
    ";": "semicolon",
    ":": "shift-semicolon",
    "'": "apostrophe",
    '"': "shift-apostrophe",
    "[": "bracket_left",
    "]": "bracket_right",
    "{": "shift-bracket_left",
    "}": "shift-bracket_right",
    "\\": "backslash",
    "`": "grave_accent",
    "~": "shift-grave_accent",
    ",": "comma",
    "?": "shift-slash",
}


def send_line(mon, line):
    for char in line + "\n":
        if char in HMP_KEYS:
            key = HMP_KEYS[char]
        elif "A" <= char <= "Z":
            key = "shift-" + char.lower()
        else:
            key = char
        mon.cmd(f"sendkey {key}")


CSI_KEYS = {
    b"A": "up", b"B": "down", b"C": "right", b"D": "left",
    b"H": "home", b"F": "end",
    b"1~": "home", b"2~": "insert", b"3~": "delete",
    b"4~": "end", b"5~": "pgup", b"6~": "pgdn",
    b"7~": "home", b"8~": "end",
}


class KeyDecoder:
    """Translate terminal bytes into HMP `sendkey` key names (US layout)."""

    def __init__(self):
        self.state = 0  # 0 normal, 1 after ESC, 2 inside CSI/SS3
        self.buf = bytearray()
        self.since = 0.0

    def tick(self, now):
        if self.state == 1 and now - self.since > 0.05:
            self.state = 0
            return ["esc"]
        if self.state == 2 and now - self.since > 0.05:
            self.state = 0
        return []

    def feed(self, b, now):
        if self.state == 1:
            if b in (0x5B, 0x4F):
                self.state = 2
                self.buf.clear()
                self.since = now
                return []
            self.state = 0
            return ["esc"] + self.feed(b, now)
        if self.state == 2:
            self.since = now
            if 0x40 <= b <= 0x7E:
                self.state = 0
                key = CSI_KEYS.get(bytes(self.buf) + bytes([b]))
                return [key] if key else []
            if len(self.buf) < 8 and 0x20 <= b <= 0x3F:
                self.buf.append(b)
            else:
                self.state = 0
            return []
        if b == 0x1B:
            self.state = 1
            self.since = now
            return []
        return self.plain(b)

    @staticmethod
    def plain(b):
        if b in (0x08, 0x7F):
            return ["backspace"]
        if b in (0x0A, 0x0D):
            return ["ret"]
        if b == 0x09:
            return ["tab"]
        if 0x01 <= b <= 0x1A:
            return ["ctrl-" + chr(0x60 + b)]
        ch = chr(b)
        if ch in HMP_KEYS:
            return [HMP_KEYS[ch]]
        if "a" <= ch <= "z" or "0" <= ch <= "9":
            return [ch]
        if "A" <= ch <= "Z":
            return ["shift-" + ch.lower()]
        return []
