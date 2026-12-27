import socket
import threading
import time


class Monitor:
    def __init__(self, port):
        self.lock = threading.Lock()
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=5)
        self.sock.settimeout(2)
        try:
            self._reply()
        except OSError:
            self.close()
            raise

    def _reply(self):
        # HMP returns an echoed command and a fresh prompt. Consume each
        # response under the same lock as its request, including sendkey.
        out = bytearray()
        while not out.endswith(b"(qemu) "):
            chunk = self.sock.recv(65536)
            if not chunk:
                raise ConnectionError("QEMU monitor closed")
            out.extend(chunk)
        return out.decode("utf-8", "replace")

    def cmd(self, line):
        with self.lock:
            self.sock.sendall(line.encode() + b"\n")
            if line == "quit":
                return ""
            response = self._reply()
            # Automated key probes must allow the default 100ms key release.
            if line.startswith(("sendkey ", "mouse_")):
                time.sleep(0.15)
            return response

    def send_key(self, key):
        with self.lock:
            self.sock.sendall(f"sendkey {key} 25\n".encode())
            self._reply()

    def quit(self):
        with self.lock:
            try:
                self.sock.sendall(b"quit\n")
            except OSError:
                pass

    def close(self):
        with self.lock:
            try:
                self.sock.close()
            except OSError:
                pass
