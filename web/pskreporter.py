#!/usr/bin/env python3
"""Zero-dependency PSKReporter IPFIX (RFC 5101) UDP spot uploader for ft8.rs."""

from __future__ import annotations

from collections import deque
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
import random
import re
import socket
import struct
import threading
import time
from typing import Any, Callable

IPFIX_VERSION = 0x000A
PSK_PEN = 30351  # 0x0000768F

TMPL_ID_RECV_BASIC = 0x9992
TMPL_ID_RECV_ANT = 0x9994
TMPL_ID_SEND_NOGRID = 0x9993
TMPL_ID_SEND_GRID = 0x9995

# Receiver templates (Set ID 0x0003) from pskreporter.info/pskdev.html
_RECV_TEMPLATE_BASIC = bytes.fromhex(
    "0003 0024 9992 0003 0001"
    "8002 FFFF 0000 768F"
    "8004 FFFF 0000 768F"
    "8008 FFFF 0000 768F"
    "0000"
)
_RECV_TEMPLATE_ANT = bytes.fromhex(
    "0003 002C 9994 0004 0001"
    "8002 FFFF 0000 768F"
    "8004 FFFF 0000 768F"
    "8008 FFFF 0000 768F"
    "8009 FFFF 0000 768F"
    "0000"
)

# Sender templates (Set ID 0x0002):
#   senderCallsign (30351.1), frequency (30351.5, 4B), sNR (30351.6, 1B),
#   mode (30351.10), informationSource (30351.11, 1B), [senderLocator (30351.3)],
#   flowStartSeconds (150, 4B)
_SEND_TEMPLATE_NOGRID = bytes.fromhex(
    "0002 0034 9993 0006"
    "8001 FFFF 0000 768F"
    "8005 0004 0000 768F"
    "8006 0001 0000 768F"
    "800A FFFF 0000 768F"
    "800B 0001 0000 768F"
    "0096 0004"
)
_SEND_TEMPLATE_GRID = bytes.fromhex(
    "0002 003C 9995 0007"
    "8001 FFFF 0000 768F"
    "8005 0004 0000 768F"
    "8006 0001 0000 768F"
    "800A FFFF 0000 768F"
    "800B 0001 0000 768F"
    "8003 FFFF 0000 768F"
    "0096 0004"
)

_CALLSIGN_WRAP_RE = re.compile(r"^[A-Z0-9]+(?:/[A-Z0-9]+){0,2}$")
_CALLSIGN_CORE_RE = re.compile(r"^[A-Z0-9]{1,3}[0-9][A-Z]{1,6}$")
_GRID_RE = re.compile(r"^[A-R]{2}[0-9]{2}(?:[A-X]{2})?$")
_NON_CALLSIGNS = {"CQ", "DE", "QRZ", "RR73", "RRR", "73", "R", "TNX", "PSE", "TEST"}

MAX_BATCH_SPOTS = 25
MAX_PACKET_BYTES = 1200
DEDUP_WINDOW_SEC = 300.0
MANUAL_FLUSH_COOLDOWN_SEC = 15.0
TEMPLATE_RESEND_PACKETS = 3
TEMPLATE_RESEND_INTERVAL_SEC = 3600.0


def is_valid_grid(token: str) -> bool:
    t = token.strip().upper()
    if not t or t == "RR73":
        return False
    return bool(_GRID_RE.match(t))


def is_valid_callsign(token: str) -> bool:
    t = token.strip().upper()
    if t.startswith("<") and t.endswith(">"):
        t = t[1:-1]
    if not t or t == "..." or t in _NON_CALLSIGNS:
        return False
    if not (3 <= len(t) <= 15) or not _CALLSIGN_WRAP_RE.match(t):
        return False
    parts = t.split("/")
    return any(_CALLSIGN_CORE_RE.match(part) for part in parts)


def _clean_callsign(token: str) -> str:
    t = token.strip().upper()
    if t.startswith("<") and t.endswith(">"):
        t = t[1:-1]
    return t


def extract_ft8_spot(msg: str) -> tuple[str, str] | None:
    """Extract (sender_callsign, sender_locator) from a decoded FT8 message."""
    tokens = msg.strip().upper().split()
    if len(tokens) < 2:
        return None

    sender_tok = ""
    grid_tok = ""

    if tokens[0] == "CQ":
        if (
            len(tokens) >= 3
            and len(tokens[1]) <= 4
            and tokens[1].isalnum()
            and not is_valid_grid(tokens[2])
            and is_valid_callsign(tokens[2])
        ):
            sender_tok = tokens[2]
            if len(tokens) >= 4:
                grid_tok = tokens[3]
        else:
            sender_tok = tokens[1]
            if len(tokens) >= 3:
                grid_tok = tokens[2]
    elif tokens[0] == "DE":
        sender_tok = tokens[1]
        if len(tokens) >= 3:
            grid_tok = tokens[2]
    else:
        # Standard QSO: <TO_CALL> <FROM_CALL> [R] [GRID|REPORT|RRR|RR73|73]
        sender_tok = tokens[1]
        if len(tokens) >= 3:
            cand = tokens[2]
            if cand == "R" and len(tokens) >= 4:
                cand = tokens[3]
            grid_tok = cand

    if "<...>" in sender_tok or sender_tok == "...":
        return None
    if not is_valid_callsign(sender_tok):
        return None

    sender_call = _clean_callsign(sender_tok)
    sender_grid = grid_tok if is_valid_grid(grid_tok) else ""
    return sender_call, sender_grid


def _encode_str(value: str) -> bytes:
    raw = value.encode("utf-8", errors="ignore")[:254]
    return bytes([len(raw)]) + raw


def _pad4(data: bytes) -> bytes:
    rem = len(data) % 4
    return data if rem == 0 else data + (b"\x00" * (4 - rem))


@dataclass(frozen=True)
class PskSpot:
    sender_callsign: str
    sender_locator: str
    frequency_hz: int
    snr: int
    mode: str
    flow_start_seconds: int


def encode_ipfix_packet(
    receiver_call: str,
    receiver_locator: str,
    software: str,
    antenna: str,
    spots: list[PskSpot],
    seq_num: int,
    session_id: int,
    send_templates: bool = True,
    export_time: int | None = None,
) -> bytes:
    if export_time is None:
        export_time = int(time.time())

    use_ant = bool(antenna.strip())
    recv_tmpl_id = TMPL_ID_RECV_ANT if use_ant else TMPL_ID_RECV_BASIC

    body = bytearray()
    if send_templates:
        body.extend(_RECV_TEMPLATE_ANT if use_ant else _RECV_TEMPLATE_BASIC)
        has_nogrid = any(not s.sender_locator for s in spots)
        has_grid = any(bool(s.sender_locator) for s in spots)
        if has_nogrid:
            body.extend(_SEND_TEMPLATE_NOGRID)
        if has_grid:
            body.extend(_SEND_TEMPLATE_GRID)

    # Receiver Data Set
    recv_payload = bytearray()
    recv_payload.extend(_encode_str(receiver_call))
    recv_payload.extend(_encode_str(receiver_locator))
    recv_payload.extend(_encode_str(software))
    if use_ant:
        recv_payload.extend(_encode_str(antenna.strip()))
    recv_padded = _pad4(bytes(recv_payload))
    body.extend(struct.pack("!HH", recv_tmpl_id, 4 + len(recv_padded)))
    body.extend(recv_padded)

    # Sender Data Sets (split by grid presence to match templates)
    nogrid_spots = [s for s in spots if not s.sender_locator]
    grid_spots = [s for s in spots if s.sender_locator]

    for tmpl_id, group in (
        (TMPL_ID_SEND_NOGRID, nogrid_spots),
        (TMPL_ID_SEND_GRID, grid_spots),
    ):
        if not group:
            continue
        group_payload = bytearray()
        for spot in group:
            snr_clamped = max(-128, min(127, int(spot.snr)))
            freq_u32 = max(0, min(0xFFFF_FFFF, int(spot.frequency_hz)))
            group_payload.extend(_encode_str(spot.sender_callsign))
            group_payload.extend(struct.pack("!I", freq_u32))
            group_payload.extend(struct.pack("!b", snr_clamped))
            group_payload.extend(_encode_str(spot.mode))
            group_payload.append(1)  # informationSource: 1 = automatically extracted
            if tmpl_id == TMPL_ID_SEND_GRID:
                group_payload.extend(_encode_str(spot.sender_locator))
            group_payload.extend(struct.pack("!I", int(spot.flow_start_seconds) & 0xFFFF_FFFF))
        padded = _pad4(bytes(group_payload))
        body.extend(struct.pack("!HH", tmpl_id, 4 + len(padded)))
        body.extend(padded)

    total_len = 16 + len(body)
    header = struct.pack(
        "!HHIII",
        IPFIX_VERSION,
        total_len,
        int(export_time) & 0xFFFF_FFFF,
        int(seq_num) & 0xFFFF_FFFF,
        int(session_id) & 0xFFFF_FFFF,
    )
    return header + bytes(body)


def slot_utc_to_unix(hhmmss: str, now_utc: datetime | None = None) -> int:
    now = now_utc or datetime.now(timezone.utc)
    try:
        hh = int(hhmmss[0:2])
        mm = int(hhmmss[2:4])
        ss = int(hhmmss[4:6])
        candidate = now.replace(hour=hh, minute=mm, second=ss, microsecond=0)
        if candidate - now > timedelta(hours=12):
            candidate -= timedelta(days=1)
        elif now - candidate > timedelta(hours=12):
            candidate += timedelta(days=1)
        return int(candidate.timestamp())
    except Exception:
        return int(now.timestamp())


class PskReporterClient:
    """Thread-safe background IPFIX uploader for PSKReporter."""

    def __init__(
        self,
        software_name: str = "ft8.rs-flex",
        on_log: Callable[[str, str], None] | None = None,
        on_status: Callable[[], None] | None = None,
    ) -> None:
        self._software = software_name
        self._on_log = on_log
        self._on_status = on_status

        self._lock = threading.Lock()
        self._enabled = False
        self._callsign = ""
        self._locator = ""
        self._antenna = ""
        self._host = "report.pskreporter.info"
        self._port = 4739
        self._interval_sec = 300

        self._sock: socket.socket | None = None
        self._session_id = random.getrandbits(32) or 1
        self._seq_num = 1
        self._packets_sent = 0
        self._spots_uploaded = 0
        self._last_upload_at = ""
        self._last_upload_ts = 0.0
        self._last_template_ts = 0.0
        self._last_error = ""
        self._last_dial_freq_hz = 0

        self._pending: list[PskSpot] = []
        self._seen: dict[tuple[str, int], tuple[float, str]] = {}
        self._next_flush_mono = 0.0

        self._stop_event = threading.Event()
        self._wake_event = threading.Event()
        self._worker = threading.Thread(
            target=self._run_loop, daemon=True, name="pskreporter-uploader"
        )
        self._worker.start()

    def update_config(self, cfg: dict[str, Any]) -> None:
        with self._lock:
            new_enabled = bool(cfg.get("pskr_enabled", False))
            new_call = str(cfg.get("pskr_callsign", "") or "").strip().upper()
            new_loc = str(cfg.get("pskr_locator", "") or "").strip().upper()
            new_ant = str(cfg.get("pskr_antenna", "") or "").strip()
            new_host = str(cfg.get("pskr_host", "report.pskreporter.info") or "").strip()
            new_port = int(cfg.get("pskr_port", 4739))
            new_interval = int(cfg.get("pskr_interval_sec", 300))

            identity_changed = (
                new_call != self._callsign
                or new_loc != self._locator
                or new_ant != self._antenna
                or new_host != self._host
                or new_port != self._port
            )

            self._enabled = new_enabled
            self._callsign = new_call
            self._locator = new_loc
            self._antenna = new_ant
            self._host = new_host or "report.pskreporter.info"
            self._port = new_port
            self._interval_sec = new_interval

            if identity_changed:
                self._packets_sent = 0
                self._last_template_ts = 0.0
                self._session_id = random.getrandbits(32) or 1
                self._seq_num = 1
                if self._sock is not None:
                    try:
                        self._sock.close()
                    except OSError:
                        pass
                    self._sock = None

            if not self._enabled:
                self._pending.clear()
                self._next_flush_mono = 0.0
            elif self._pending and self._next_flush_mono == 0.0:
                self._schedule_next_flush_locked()

        self._wake_event.set()
        self._notify_status()

    def record_decode(self, row: dict[str, Any], dial_freq_hz: int) -> None:
        spot_parsed = extract_ft8_spot(str(row.get("msg", "")))
        if spot_parsed is None:
            return
        sender_call, sender_grid = spot_parsed
        audio_hz = int(row.get("freq", 0))
        rf_hz = int(dial_freq_hz) + audio_hz
        snr = int(row.get("snr", 0))
        utc_str = str(row.get("utc", ""))
        flow_ts = slot_utc_to_unix(utc_str)

        flush_now = False
        with self._lock:
            if dial_freq_hz > 0:
                self._last_dial_freq_hz = dial_freq_hz
            if not self._enabled or not self._callsign or not self._locator or dial_freq_hz <= 0:
                return
            if sender_call == self._callsign:
                return

            now_mono = time.monotonic()
            band_key = rf_hz // 1_000_000
            dedup_key = (sender_call, band_key)

            # Prune expired dedup entries lazily
            if len(self._seen) > 4096:
                cutoff = now_mono - DEDUP_WINDOW_SEC
                self._seen = {k: v for k, v in self._seen.items() if v[0] > cutoff}

            prev = self._seen.get(dedup_key)
            if prev is not None:
                prev_mono, prev_grid = prev
                if (now_mono - prev_mono) < DEDUP_WINDOW_SEC:
                    # Only re-report within 5 min if we newly learned their grid square.
                    if not (sender_grid and not prev_grid):
                        return

            self._seen[dedup_key] = (now_mono, sender_grid)

            # Replace pending entry for the same (callsign, band) if it upgrades grid/time
            self._pending = [
                p
                for p in self._pending
                if not (p.sender_callsign == sender_call and (p.frequency_hz // 1_000_000) == band_key)
            ]
            self._pending.append(
                PskSpot(
                    sender_callsign=sender_call,
                    sender_locator=sender_grid,
                    frequency_hz=rf_hz,
                    snr=snr,
                    mode="FT8",
                    flow_start_seconds=flow_ts,
                )
            )

            if self._next_flush_mono == 0.0:
                self._schedule_next_flush_locked()
            if len(self._pending) >= MAX_BATCH_SPOTS:
                flush_now = True

        if flush_now:
            self._wake_event.set()
        self._notify_status()

    def flush_now(self, bypass_cooldown: bool = False) -> tuple[bool, int, str]:
        with self._lock:
            if not self._enabled:
                return False, 0, "PSKReporter 上报未启用"
            if not self._callsign or not self._locator:
                return False, 0, "请先配置接收台呼号与网格"
            if not self._pending:
                return True, 0, "当前没有待上传的呼号记录"
            now_mono = time.monotonic()
            if (
                not bypass_cooldown
                and self._last_upload_ts > 0.0
                and (now_mono - self._last_upload_ts) < MANUAL_FLUSH_COOLDOWN_SEC
            ):
                wait_s = int(MANUAL_FLUSH_COOLDOWN_SEC - (now_mono - self._last_upload_ts)) + 1
                return False, 0, f"上报过于频繁，请等待 {wait_s} 秒后再试"

        sent = self._flush_pending(manual=True)
        if sent > 0:
            return True, sent, f"已向 PSKReporter 上传 {sent} 条接收记录"
        with self._lock:
            err = self._last_error or "发送失败"
        return False, 0, err

    def get_status(self) -> dict[str, Any]:
        with self._lock:
            next_in = 0
            if self._enabled and self._pending and self._next_flush_mono > 0:
                next_in = max(0, int(self._next_flush_mono - time.monotonic()))
            return {
                "enabled": self._enabled,
                "callsign": self._callsign,
                "locator": self._locator,
                "host": self._host,
                "port": self._port,
                "interval_sec": self._interval_sec,
                "pending_count": len(self._pending),
                "uploaded_count": self._spots_uploaded,
                "packets_sent": self._packets_sent,
                "last_upload_at": self._last_upload_at,
                "last_error": self._last_error,
                "dial_freq_hz": self._last_dial_freq_hz,
                "next_flush_in_sec": next_in,
            }

    def shutdown(self) -> None:
        self._stop_event.set()
        self._wake_event.set()
        self._worker.join(timeout=2.0)
        with self._lock:
            if self._sock is not None:
                try:
                    self._sock.close()
                except OSError:
                    pass
                self._sock = None

    def _schedule_next_flush_locked(self) -> None:
        jitter = random.uniform(0.0, 30.0)
        self._next_flush_mono = time.monotonic() + self._interval_sec + jitter

    def _run_loop(self) -> None:
        while not self._stop_event.is_set():
            wait_sec = 5.0
            should_flush = False
            with self._lock:
                if self._enabled and self._pending:
                    now_mono = time.monotonic()
                    if len(self._pending) >= MAX_BATCH_SPOTS or (
                        self._next_flush_mono > 0.0 and now_mono >= self._next_flush_mono
                    ):
                        should_flush = True
                    elif self._next_flush_mono > 0.0:
                        wait_sec = min(5.0, max(0.2, self._next_flush_mono - now_mono))

            if should_flush:
                self._flush_pending(manual=False)
                continue

            self._wake_event.wait(timeout=wait_sec)
            self._wake_event.clear()

    def _flush_pending(self, manual: bool) -> int:
        total_sent = 0
        while True:
            with self._lock:
                if not self._enabled or not self._pending or not self._callsign or not self._locator:
                    self._next_flush_mono = 0.0
                    break

                batch = self._pending[:MAX_BATCH_SPOTS]
                callsign = self._callsign
                locator = self._locator
                antenna = self._antenna
                software = self._software
                host = self._host
                port = self._port
                seq_num = self._seq_num
                session_id = self._session_id
                now_mono = time.monotonic()
                send_templates = (
                    self._packets_sent < TEMPLATE_RESEND_PACKETS
                    or (now_mono - self._last_template_ts) >= TEMPLATE_RESEND_INTERVAL_SEC
                )

                packet = encode_ipfix_packet(
                    receiver_call=callsign,
                    receiver_locator=locator,
                    software=software,
                    antenna=antenna,
                    spots=batch,
                    seq_num=seq_num,
                    session_id=session_id,
                    send_templates=send_templates,
                )
                while len(packet) > MAX_PACKET_BYTES and len(batch) > 1:
                    batch = batch[:-1]
                    packet = encode_ipfix_packet(
                        receiver_call=callsign,
                        receiver_locator=locator,
                        software=software,
                        antenna=antenna,
                        spots=batch,
                        seq_num=seq_num,
                        session_id=session_id,
                        send_templates=send_templates,
                    )

                if self._sock is None:
                    self._sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
                sock = self._sock

            try:
                sock.sendto(packet, (host, port))
            except Exception as exc:
                with self._lock:
                    self._last_error = f"PSKReporter UDP 发送失败 ({host}:{port}): {exc}"
                    if self._pending:
                        self._schedule_next_flush_locked()
                self._log("error", self._last_error)
                self._notify_status()
                break

            with self._lock:
                sent_n = len(batch)
                del self._pending[:sent_n]
                self._seq_num = (self._seq_num + sent_n) & 0xFFFF_FFFF
                self._packets_sent += 1
                self._spots_uploaded += sent_n
                self._last_upload_ts = time.monotonic()
                self._last_upload_at = datetime.now(timezone.utc).strftime("%H:%M:%SZ")
                if send_templates:
                    self._last_template_ts = self._last_upload_ts
                self._last_error = ""
                if self._pending:
                    self._schedule_next_flush_locked()
                else:
                    self._next_flush_mono = 0.0
                total_sent += sent_n

            kind = "手动" if manual else "定时"
            self._log(
                "info",
                f"PSKReporter {kind}上传 {sent_n} 条接收记录 -> {host}:{port} ({len(packet)} bytes)",
            )
            self._notify_status()

            if not self._pending:
                break

        return total_sent

    def _log(self, level: str, message: str) -> None:
        if self._on_log is not None:
            try:
                self._on_log(level, message)
            except Exception:
                pass

    def _notify_status(self) -> None:
        if self._on_status is not None:
            try:
                self._on_status()
            except Exception:
                pass

