#!/usr/bin/env python3
"""Read-only FlexRadio SmartSDR VITA-49 S-Meter monitor (passive TCP + UDP)."""

from __future__ import annotations

from collections import deque
import math
import socket
import struct
import threading
import time
from typing import Any, Callable

FLEX_OUI_CLASS_METER = 0x8002
SMETER_S9_DBM = -73.0
SMETER_S0_DBM = -127.0
SMETER_MAX_DBM = -13.0  # S9+60
KEEPALIVE_INTERVAL_SEC = 15.0
EMIT_INTERVAL_SEC = 0.25
PEAK_WINDOW_SEC = 2.0
STALE_TIMEOUT_SEC = 4.0


def dbm_to_s_meter(dbm: float) -> dict[str, Any]:
    """Convert dBm to standard HF S-meter reading (S9 = -73 dBm, 6 dB/S-unit)."""
    val = float(dbm)
    if not math.isfinite(val):
        val = SMETER_S0_DBM

    if val >= SMETER_S9_DBM:
        over = int(round(val - SMETER_S9_DBM))
        s_text = "S9" if over <= 0 else f"S9+{over}"
        pct = 60.0 + max(0.0, min(40.0, ((val - SMETER_S9_DBM) / 60.0) * 40.0))
    else:
        s_float = max(0.0, 9.0 + (val - SMETER_S9_DBM) / 6.0)
        s_int = max(0, min(9, int(round(s_float))))
        s_text = f"S{s_int}"
        pct = max(0.0, min(60.0, ((val - SMETER_S0_DBM) / (SMETER_S9_DBM - SMETER_S0_DBM)) * 60.0))

    return {
        "dbm": round(val, 1),
        "s_text": s_text,
        "pct": round(pct, 1),
    }


def parse_meter_list(reply_body: str) -> dict[int, dict[str, str]]:
    """Parse SmartSDR `meter list` `#`-delimited `id.field=val` response."""
    meters: dict[int, dict[str, str]] = {}
    for token in str(reply_body or "").split("#"):
        if "=" not in token:
            continue
        left, val = token.split("=", 1)
        if "." not in left:
            continue
        mid_s, field = left.split(".", 1)
        mid_s = mid_s.strip()
        if not mid_s.isdigit():
            continue
        meters.setdefault(int(mid_s), {})[field.strip()] = val.strip()
    return meters


def select_slice_s_meter(
    meters: dict[int, dict[str, str]], slice_id: str = "0"
) -> tuple[int, dict[str, str]] | None:
    """Pick the slice passband S-meter (`src=SLC`, `num=<slice_id>`, `nam=LEVEL`)."""
    want_num = str(slice_id if slice_id != "" else "0").strip()
    candidates: list[tuple[int, int, int, int, dict[str, str]]] = []
    for mid, info in meters.items():
        if info.get("src", "").upper() != "SLC":
            continue
        num = info.get("num", "").strip()
        nam = info.get("nam", "").strip().upper()
        unit = info.get("unit", "").strip().lower()
        if unit and unit not in ("dbm", "dbfs"):
            continue
        num_match = 1 if num == want_num else 0
        if nam == "LEVEL":
            nam_rank = 4
        elif nam == "AGC+":
            nam_rank = 3
        elif nam == "24KHZ":
            nam_rank = 2
        elif nam == "ESC":
            nam_rank = 1
        else:
            nam_rank = 0
        if nam_rank == 0:
            continue
        candidates.append((num_match, nam_rank, -mid, mid, info))
    if not candidates:
        return None
    _, _, _, best_mid, best_info = max(candidates)
    return best_mid, best_info


def parse_vita49_meter_packet(data: bytes) -> list[tuple[int, float]]:
    """Decode FlexRadio SmartSDR VITA-49 meter packet into `(meter_id, value_dbm)` pairs."""
    if len(data) < 16:
        return []
    hdr = struct.unpack("!I", data[:4])[0]
    pkt_type = (hdr >> 28) & 0xF
    has_class = bool((hdr >> 27) & 0x1)
    has_trailer = bool((hdr >> 26) & 0x1)
    tsi = (hdr >> 22) & 0x3
    tsf = (hdr >> 20) & 0x3
    words = hdr & 0xFFFF

    if pkt_type not in (1, 3):
        return []
    pkt_bytes = words * 4
    if pkt_bytes < 16 or pkt_bytes > len(data):
        return []

    off = 4
    off += 4  # stream_id (present for pkt_type 1 and 3)
    if has_class:
        if off + 8 > pkt_bytes:
            return []
        class_id = struct.unpack("!Q", data[off : off + 8])[0]
        off += 8
        if (class_id & 0xFFFF) != FLEX_OUI_CLASS_METER:
            return []
    if tsi:
        off += 4
    if tsf:
        off += 8

    payload_end = pkt_bytes - (4 if has_trailer else 0)
    if off >= payload_end:
        return []

    out: list[tuple[int, float]] = []
    pos = off
    while pos + 4 <= payload_end:
        meter_id, raw_val = struct.unpack("!Hh", data[pos : pos + 4])
        out.append((meter_id, raw_val / 128.0))
        pos += 4
    return out


class FlexMeterMonitor:
    """Background passive reader streaming real-time FlexRadio S-meter values."""

    def __init__(
        self,
        on_update: Callable[[dict[str, Any]], None] | None = None,
        emit_interval: float = EMIT_INTERVAL_SEC,
        reconnect_delay: float = 3.0,
    ) -> None:
        self._on_update = on_update
        self._emit_interval = max(0.05, float(emit_interval))
        self._reconnect_delay = max(0.2, float(reconnect_delay))

        self._lock = threading.Lock()
        self._wake = threading.Event()
        self._stop = threading.Event()

        self._target: tuple[str, int, str] = ("", 4992, "0")
        self._generation = 0

        self._meter_id: int | None = None
        self._meter_name = ""
        self._slice_id = ""
        self._dbm: float | None = None
        self._peak_dbm: float | None = None
        self._last_rx_mono = 0.0
        self._history: deque[tuple[float, float]] = deque(maxlen=64)

        self._thread = threading.Thread(
            target=self._run_loop, daemon=True, name="flex-smeter"
        )
        self._thread.start()

    def configure(self, host: str, port: int = 4992, slice_id: str = "0") -> None:
        norm = (
            str(host or "").strip(),
            int(port or 4992),
            str(slice_id if slice_id != "" else "0").strip(),
        )
        changed = False
        with self._lock:
            if norm != self._target:
                self._target = norm
                self._generation += 1
                changed = True
                if not norm[0]:
                    self._clear_reading_locked()
        if changed:
            self._wake.set()
            if not norm[0] and self._on_update is not None:
                self._on_update(self.get_snapshot())

    def shutdown(self) -> None:
        self._stop.set()
        self._wake.set()
        if self._thread.is_alive():
            self._thread.join(timeout=2.0)

    def _clear_reading_locked(self) -> None:
        self._meter_id = None
        self._meter_name = ""
        self._slice_id = ""
        self._dbm = None
        self._peak_dbm = None
        self._last_rx_mono = 0.0
        self._history.clear()

    def get_snapshot(self) -> dict[str, Any]:
        now = time.monotonic()
        with self._lock:
            stale = (
                self._dbm is None
                or self._last_rx_mono <= 0.0
                or (now - self._last_rx_mono) > STALE_TIMEOUT_SEC
            )
            if stale:
                return {
                    "active": False,
                    "dbm": None,
                    "s_text": "--",
                    "pct": 0.0,
                    "peak_dbm": None,
                    "peak_s_text": "--",
                    "peak_pct": 0.0,
                    "meter_id": self._meter_id,
                    "meter_name": self._meter_name,
                    "slice_id": self._slice_id,
                }
            assert self._dbm is not None
            cur = dbm_to_s_meter(self._dbm)
            pk_val = self._peak_dbm if self._peak_dbm is not None else self._dbm
            pk = dbm_to_s_meter(pk_val)
            return {
                "active": True,
                "dbm": cur["dbm"],
                "s_text": cur["s_text"],
                "pct": cur["pct"],
                "peak_dbm": pk["dbm"],
                "peak_s_text": pk["s_text"],
                "peak_pct": pk["pct"],
                "meter_id": self._meter_id,
                "meter_name": self._meter_name,
                "slice_id": self._slice_id,
            }

    def _record_sample(self, dbm: float) -> None:
        now = time.monotonic()
        with self._lock:
            self._dbm = dbm
            self._last_rx_mono = now
            self._history.append((now, dbm))
            cutoff = now - PEAK_WINDOW_SEC
            while self._history and self._history[0][0] < cutoff:
                self._history.popleft()
            self._peak_dbm = max(v for _, v in self._history) if self._history else dbm

    def _run_loop(self) -> None:
        while not self._stop.is_set():
            with self._lock:
                host, port, slice_id = self._target
                gen = self._generation
            self._wake.clear()

            if not host:
                self._wake.wait(timeout=1.0)
                continue

            try:
                self._stream_session(host, port, slice_id, gen)
            except Exception:
                pass

            if self._stop.is_set():
                break

            with self._lock:
                same_target = self._generation == gen
                if same_target:
                    self._clear_reading_locked()
            if same_target:
                if self._on_update is not None:
                    self._on_update(self.get_snapshot())
                self._wake.wait(timeout=self._reconnect_delay)

    def _stream_session(self, host: str, port: int, slice_id: str, gen: int) -> None:
        tcp: socket.socket | None = None
        udp: socket.socket | None = None
        meter_id: int | None = None
        seq = 0
        buf = ""

        def target_changed() -> bool:
            if self._stop.is_set():
                return True
            with self._lock:
                return self._generation != gen

        def read_tcp_line(sock: socket.socket, deadline: float) -> str:
            nonlocal buf
            while "\n" not in buf:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or target_changed():
                    raise TimeoutError("SmartSDR meter handshake timeout")
                sock.settimeout(min(0.5, remaining))
                chunk = sock.recv(4096)
                if not chunk:
                    raise ConnectionError("SmartSDR TCP closed")
                buf += chunk.decode("utf-8", errors="replace")
            line, buf = buf.split("\n", 1)
            return line.rstrip("\r")

        def send_cmd(sock: socket.socket, cmd: str, timeout: float = 4.0) -> tuple[int, str]:
            nonlocal seq
            seq += 1
            my_seq = seq
            sock.sendall(f"C{my_seq}|{cmd}\n".encode("utf-8"))
            deadline = time.monotonic() + timeout
            prefix = f"R{my_seq}|"
            while True:
                line = read_tcp_line(sock, deadline)
                if line.startswith(prefix):
                    parts = line.split("|", 2)
                    code_s = parts[1].strip() if len(parts) > 1 else "1"
                    msg = parts[2].strip() if len(parts) > 2 else ""
                    try:
                        return int(code_s, 16), msg
                    except ValueError:
                        return 1, msg

        try:
            udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            udp.bind(("0.0.0.0", 0))
            udp.settimeout(0.15)
            udp_port = udp.getsockname()[1]

            tcp = socket.create_connection((host, port), timeout=5.0)
            tcp.settimeout(2.0)

            # Wait for SmartSDR session handle `H...`
            hs_deadline = time.monotonic() + 4.0
            while True:
                line = read_tcp_line(tcp, hs_deadline)
                if line.startswith("H") and len(line) > 1:
                    break

            code, msg = send_cmd(tcp, "meter list")
            if code != 0:
                return
            meters = parse_meter_list(msg)
            selected = select_slice_s_meter(meters, slice_id=slice_id)
            if selected is None:
                return
            meter_id, meter_info = selected

            code, _ = send_cmd(tcp, f"client udpport {udp_port}")
            if code != 0:
                return
            code, _ = send_cmd(tcp, f"sub meter {meter_id}")
            if code != 0:
                return

            with self._lock:
                self._meter_id = meter_id
                self._meter_name = meter_info.get("nam", "LEVEL")
                self._slice_id = meter_info.get("num", slice_id)

            tcp.setblocking(False)
            last_ping = time.monotonic()
            last_emit = 0.0

            while not target_changed():
                # Receive UDP VITA-49 meter packets
                try:
                    data, _ = udp.recvfrom(4096)
                    pairs = parse_vita49_meter_packet(data)
                    for m_id, val_dbm in pairs:
                        if m_id == meter_id:
                            self._record_sample(val_dbm)
                            now = time.monotonic()
                            if (now - last_emit) >= self._emit_interval:
                                last_emit = now
                                if self._on_update is not None:
                                    self._on_update(self.get_snapshot())
                except socket.timeout:
                    pass

                # Drain TCP non-blocking to detect disconnect or meter removal
                try:
                    chunk = tcp.recv(4096)
                    if chunk == b"":
                        break
                    text = chunk.decode("utf-8", errors="replace")
                    if f"meter {meter_id} removed" in text:
                        break
                except BlockingIOError:
                    pass

                # Periodic TCP keepalive ping
                now = time.monotonic()
                if (now - last_ping) >= KEEPALIVE_INTERVAL_SEC:
                    seq += 1
                    tcp.setblocking(True)
                    tcp.settimeout(2.0)
                    tcp.sendall(f"C{seq}|ping\n".encode("utf-8"))
                    tcp.setblocking(False)
                    last_ping = now
        finally:
            if tcp is not None:
                if meter_id is not None:
                    try:
                        tcp.setblocking(True)
                        tcp.settimeout(0.5)
                        seq += 1
                        tcp.sendall(f"C{seq}|unsub meter {meter_id}\n".encode("utf-8"))
                    except OSError:
                        pass
                try:
                    tcp.close()
                except OSError:
                    pass
            if udp is not None:
                try:
                    udp.close()
                except OSError:
                    pass
