"""Minimal Chrome DevTools Protocol client over a raw WebSocket (stdlib only)."""
import base64
import json
import os
import socket
import struct
import subprocess
import time
import urllib.request
from urllib.parse import urlparse


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def http_json(url, method="GET", timeout=5.0):
    req = urllib.request.Request(url, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


class WebSocket:
    def __init__(self, url, timeout=30.0):
        u = urlparse(url)
        self.sock = socket.create_connection((u.hostname, u.port), timeout=timeout)
        self.sock.settimeout(timeout)
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        path = u.path + ("?" + u.query if u.query else "")
        req = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {u.hostname}:{u.port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(req.encode("ascii"))
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise RuntimeError("websocket handshake closed")
            buf += chunk
        head, self.buf = buf.split(b"\r\n\r\n", 1)
        status = head.split(b"\r\n", 1)[0]
        if b" 101 " not in status:
            raise RuntimeError(f"websocket upgrade failed: {status!r}")

    def _recv_exact(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(max(4096, n - len(self.buf)))
            if not chunk:
                raise ConnectionError("websocket closed")
            self.buf += chunk
        data, self.buf = self.buf[:n], self.buf[n:]
        return data

    def _send_frame(self, opcode, payload):
        mask = os.urandom(4)
        header = bytes([0x80 | opcode])
        n = len(payload)
        if n < 126:
            header += bytes([0x80 | n])
        elif n < 65536:
            header += bytes([0x80 | 126]) + struct.pack(">H", n)
        else:
            header += bytes([0x80 | 127]) + struct.pack(">Q", n)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(header + mask + masked)

    def send_text(self, text):
        self._send_frame(0x1, text.encode("utf-8"))

    def close(self):
        try:
            self._send_frame(0x8, b"")
        except Exception:
            pass
        try:
            self.sock.close()
        except Exception:
            pass

    def recv_text(self):
        fragments = []
        while True:
            b1, b2 = self._recv_exact(2)
            fin = b1 >> 7
            opcode = b1 & 0x0F
            masked = b2 >> 7
            length = b2 & 0x7F
            if length == 126:
                length = struct.unpack(">H", self._recv_exact(2))[0]
            elif length == 127:
                length = struct.unpack(">Q", self._recv_exact(8))[0]
            mask = self._recv_exact(4) if masked else None
            payload = self._recv_exact(length) if length else b""
            if mask:
                payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
            if opcode == 0x9:  # ping
                self._send_frame(0xA, payload)
                continue
            if opcode == 0xA:  # pong
                continue
            if opcode == 0x8:  # close
                raise ConnectionError("websocket close frame")
            if opcode == 0x2:  # binary: ignore
                continue
            fragments.append(payload)
            if fin:
                return b"".join(fragments).decode("utf-8")


class CDP:
    def __init__(self, ws_url, timeout=30.0):
        self.ws = WebSocket(ws_url, timeout=timeout)
        self.next_id = 0
        self.events = []

    def _read_message(self, timeout):
        self.ws.sock.settimeout(timeout)
        raw = self.ws.recv_text()
        msg = json.loads(raw)
        if "id" not in msg:
            msg["__recv__"] = time.monotonic()
            self.events.append(msg)
        return msg

    def call(self, method, params=None, timeout=30.0):
        self.next_id += 1
        want = self.next_id
        self.ws.send_text(json.dumps({"id": want, "method": method, "params": params or {}}))
        deadline = time.monotonic() + timeout
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"CDP call timeout: {method}")
            msg = self._read_message(left)
            if msg.get("id") == want:
                if "error" in msg:
                    raise RuntimeError(f"CDP error {method}: {msg['error']}")
                return msg.get("result", {})

    def wait_event(self, name, timeout=30.0, since=0):
        deadline = time.monotonic() + timeout
        while True:
            for i in range(since, len(self.events)):
                ev = self.events[i]
                if ev.get("method") == name:
                    return ev, i + 1
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"CDP event timeout: {name}")
            msg = self._read_message(left)
            if "id" in msg:
                # response to some earlier call; ignore for event waits
                pass

    def drain_events(self, timeout=0.01):
        # Keep socket timeout tiny to collect already-arrived events.
        while True:
            try:
                self.ws.sock.settimeout(timeout)
                raw = self.ws.recv_text()
                self.events.append(json.loads(raw))
            except Exception:
                break

    def close(self):
        self.ws.close()


def snapshot_metrics(cdp):
    res = cdp.call("Performance.getMetrics")
    return {m["name"]: m["value"] for m in res["metrics"]}


def js_value(cdp, expression, timeout=30.0):
    res = cdp.call(
        "Runtime.evaluate",
        {"expression": expression, "returnByValue": True, "awaitPromise": False},
        timeout=timeout,
    )
    if "exceptionDetails" in res:
        return {"__error__": res["exceptionDetails"]}
    return res.get("result", {}).get("value")


def launch_chrome(chrome_exe, port, profile_dir, width=1320, height=860):
    os.makedirs(profile_dir, exist_ok=True)
    args = [
        chrome_exe,
        "--headless=new",
        f"--remote-debugging-port={port}",
        f"--user-data-dir={profile_dir}",
        f"--window-size={width},{height}",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--disable-sync",
        "--disable-background-networking",
        "--disable-component-update",
        "--mute-audio",
        "about:blank",
    ]
    proc = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return proc


def wait_devtools(port, timeout=20.0):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            version = http_json(f"http://127.0.0.1:{port}/json/version", timeout=1.5)
            return version
        except Exception as exc:  # noqa: BLE001
            last = exc
            time.sleep(0.15)
    raise TimeoutError(f"DevTools not ready: {last}")


def page_target(port):
    deadline = time.monotonic() + 10.0
    while time.monotonic() < deadline:
        try:
            targets = http_json(f"http://127.0.0.1:{port}/json/list", timeout=2.0)
            for t in targets:
                if t.get("type") == "page" and t.get("webSocketDebuggerUrl"):
                    return t
        except Exception:
            pass
        time.sleep(0.1)
    # Try creating a new target (PUT is required by recent Chrome).
    try:
        t = http_json(f"http://127.0.0.1:{port}/json/new?about:blank", method="PUT", timeout=5.0)
        if t.get("webSocketDebuggerUrl"):
            return t
    except Exception as exc:  # noqa: BLE001
        raise RuntimeError(f"no page target: {exc}")
    raise RuntimeError("no page target")
