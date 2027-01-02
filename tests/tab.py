# A tab of FrIDE's, a terminal, as the browser has it: a websocket.
import base64, json, os, re, socket, struct, threading, time
class Tab:
    def __init__(self, port, at, ident, name="127.0.0.1:17777"):
        "port is where FrIDE can be reached, name how it knows itself"
        self.seen = ""; self.s = socket.create_connection(("127.0.0.1", port))
        self.s.sendall(f"GET /ws/term?node={at}&id={ident} HTTP/1.1\r\nHost: {name}\r\nOrigin: http://{name}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {base64.b64encode(os.urandom(16)).decode()}\r\n\r\n".encode())
        self.f = self.s.makefile("rb"); first = self.f.readline()
        if b" 101 " not in first: raise AssertionError(f"no terminal: {first}")
        while self.f.readline().strip(): pass
        threading.Thread(target=self.listen, daemon=True).start(); self.put({"type": "resize", "cols": 160, "rows": 50})
    def listen(self):
        try:
            while h := self.f.read(2):
                n = h[1] & 127; n = struct.unpack(">H", self.f.read(2))[0] if n == 126 else struct.unpack(">Q", self.f.read(8))[0] if n == 127 else n; b = self.f.read(n)
                if h[0] & 15 in (0, 1, 2): self.seen += b.decode(errors="replace")
                elif h[0] & 15 == 9: self.frame(10, b)
        except (OSError, ValueError, struct.error): pass
    def frame(self, kind, b): self.s.sendall(bytes([128 | kind]) + (bytes([128 | len(b)]) if len(b) < 126 else bytes([254]) + struct.pack(">H", len(b))) + bytes(4) + b)
    def put(self, m): self.frame(1, json.dumps(m).encode())
    def type(self, t): self.put({"type": "data", "data": t})
    def text(self): return re.sub(r"\x1b\[[0-9;?<>=]*[ -/]*[@-~]|\x1b[\]P_][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b.", " ", self.seen)
    def wait(self, pattern, most=120):
        end = time.monotonic() + most
        while time.monotonic() < end:
            if m := re.search(pattern, self.text(), re.S): return m
            time.sleep(.1)
        raise AssertionError(f"the terminal never showed {pattern!r}: {self.text()[-1500:]}")
