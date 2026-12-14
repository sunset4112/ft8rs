#!/usr/bin/env python3
"""Minimal SmartSDR TCP control client for switching FlexRadio slice frequency and mode."""

from __future__ import annotations

import math
import shlex
import socket
import time
from typing import Any

VALID_RADIO_MODES = ("DIGU", "USB", "LSB", "DIGL", "CW", "AM", "FM")

FT8_BANDS = (
    {"band": "160m", "freq_mhz": 1.840},
    {"band": "80m", "freq_mhz": 3.573},
    {"band": "60m", "freq_mhz": 5.357},
    {"band": "40m", "freq_mhz": 7.074},
    {"band": "30m", "freq_mhz": 10.136},
    {"band": "20m", "freq_mhz": 14.074},
    {"band": "17m", "freq_mhz": 18.100},
    {"band": "15m", "freq_mhz": 21.074},
    {"band": "12m", "freq_mhz": 24.915},
    {"band": "10m", "freq_mhz": 28.074},
    {"band": "6m", "freq_mhz": 50.313},
)

MIN_FREQ_MHZ = 0.03
MAX_FREQ_MHZ = 60.0


class FlexControlError(RuntimeError):
    """Raised when SmartSDR TCP discovery, slice lookup, or command execution fails."""


class FlexValidationError(ValueError):
    """Raised when frequency or radio mode inputs are invalid."""


def normalize_radio_mode(mode: Any) -> str:
    value = str(mode or "").strip().upper()
    if value not in VALID_RADIO_MODES:
        raise FlexValidationError(
            f"Unsupported radio mode: {value or '<empty>'}. Allowed: {', '.join(VALID_RADIO_MODES)}"
        )
    return value


def normalize_freq_mhz(freq_mhz: Any) -> float:
    try:
        value = float(freq_mhz)
    except (TypeError, ValueError) as exc:
        raise FlexValidationError(f"Invalid frequency MHz: {freq_mhz!r}") from exc
    if not math.isfinite(value) or value < MIN_FREQ_MHZ or value > MAX_FREQ_MHZ:
        raise FlexValidationError(
            f"Frequency MHz must be between {MIN_FREQ_MHZ} and {MAX_FREQ_MHZ}, got {value}"
        )
    return round(value, 6)


def _parse_kv_tokens(tokens: list[str]) -> dict[str, str]:
    parsed: dict[str, str] = {}
    for token in tokens:
        if "=" not in token:
            continue
        key, val = token.split("=", 1)
        parsed[key.strip()] = val.strip()
    return parsed


def _split_tokens(text: str) -> list[str]:
    try:
        return shlex.split(text)
    except ValueError:
        return text.split()


def _normalize_handle(handle: str) -> str:
    raw = str(handle or "").strip().lower()
    if raw.startswith("0x"):
        raw = raw[2:]
    return raw.lstrip("0") or "0"


def _slice_letter(slice_id: str, props: dict[str, str]) -> str:
    letter = props.get("index_letter") or props.get("slice_letter") or ""
    if letter:
        return letter
    if slice_id.isdigit():
        idx = int(slice_id)
        if 0 <= idx < 26:
            return chr(ord("A") + idx)
    return slice_id


class _SmartSdrSession:
    def __init__(self, host: str, port: int, timeout: float = 5.0) -> None:
        self.host = host
        self.port = port
        self.timeout = timeout
        self.sock: socket.socket | None = None
        self.buf = ""
        self.seq = 0
        self.handle = ""
        self.clients: dict[str, dict[str, str]] = {}
        self.slices: dict[str, dict[str, str]] = {}

    def __enter__(self) -> "_SmartSdrSession":
        self.sock = socket.create_connection((self.host, self.port), timeout=self.timeout)
        self.sock.settimeout(self.timeout)
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        if self.sock is not None:
            try:
                self.sock.close()
            except OSError:
                pass
            self.sock = None

    def _read_line(self, deadline: float) -> str:
        assert self.sock is not None
        while "\n" not in self.buf:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise FlexControlError(f"Timed out waiting for SmartSDR response from {self.host}:{self.port}")
            self.sock.settimeout(remaining)
            try:
                chunk = self.sock.recv(4096)
            except socket.timeout as exc:
                raise FlexControlError(
                    f"Timed out reading SmartSDR response from {self.host}:{self.port}"
                ) from exc
            if not chunk:
                raise FlexControlError(f"SmartSDR connection closed by {self.host}:{self.port}")
            self.buf += chunk.decode("utf-8", errors="replace")
        line, self.buf = self.buf.split("\n", 1)
        return line.rstrip("\r")

    def _process_status_line(self, line: str) -> None:
        if not line.startswith("S") or "|" not in line:
            return
        _, body = line.split("|", 1)
        tokens = _split_tokens(body.strip())
        if len(tokens) < 2:
            return
        kind = tokens[0]
        obj_id = tokens[1]
        props = _parse_kv_tokens(tokens[2:])
        if kind == "client":
            norm_id = _normalize_handle(obj_id)
            entry = self.clients.setdefault(norm_id, {"raw_id": obj_id})
            entry.update(props)
        elif kind == "slice":
            entry = self.slices.setdefault(obj_id, {"slice_id": obj_id})
            entry.update(props)

    def wait_handshake(self) -> None:
        deadline = time.monotonic() + self.timeout
        while time.monotonic() < deadline:
            line = self._read_line(deadline)
            if line.startswith("H") and len(line) > 1:
                self.handle = line[1:].strip()
                return
            self._process_status_line(line)
        raise FlexControlError(f"SmartSDR handshake did not return session handle from {self.host}:{self.port}")

    def command(self, cmd: str, settle_seconds: float = 0.0) -> tuple[int, str]:
        assert self.sock is not None
        self.seq += 1
        seq = self.seq
        payload = f"C{seq}|{cmd}\n".encode("utf-8")
        self.sock.sendall(payload)
        deadline = time.monotonic() + self.timeout
        prefix = f"R{seq}|"
        while True:
            line = self._read_line(deadline)
            if line.startswith(prefix):
                parts = line.split("|", 2)
                code_str = parts[1].strip() if len(parts) > 1 else "1"
                msg = parts[2].strip() if len(parts) > 2 else ""
                try:
                    code = int(code_str, 16)
                except ValueError:
                    code = 1
                if settle_seconds > 0:
                    self.drain_status(settle_seconds)
                return code, msg
            self._process_status_line(line)

    def drain_status(self, duration: float) -> None:
        assert self.sock is not None
        deadline = time.monotonic() + duration
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            self.sock.settimeout(remaining)
            try:
                chunk = self.sock.recv(4096)
            except socket.timeout:
                break
            if not chunk:
                break
            self.buf += chunk.decode("utf-8", errors="replace")
            while "\n" in self.buf:
                line, self.buf = self.buf.split("\n", 1)
                self._process_status_line(line.rstrip("\r"))


def _select_target_slice(
    clients: dict[str, dict[str, str]],
    slices: dict[str, dict[str, str]],
    dax_channel: int,
    station: str,
) -> tuple[str, dict[str, str], str]:
    if not slices:
        raise FlexControlError("No active SmartSDR slice found on radio")

    want_station = station.strip().lower()
    matching_handles: set[str] = set()
    handle_to_station: dict[str, str] = {}
    for norm_id, cprops in clients.items():
        cstation = cprops.get("station", "").strip()
        if cstation:
            handle_to_station[norm_id] = cstation
            if want_station and cstation.lower() == want_station:
                matching_handles.add(norm_id)

    def score_slice(item: tuple[str, dict[str, str]]) -> tuple[int, int, int, int, int]:
        sid, props = item
        ch = props.get("dax", "")
        in_use = 1 if props.get("in_use", "1") != "0" else 0
        c_handle = _normalize_handle(props.get("client_handle", ""))
        station_match = 1 if (want_station and c_handle in matching_handles) else 0
        dax_match = 1 if (dax_channel > 0 and ch == str(dax_channel)) else 0
        active_match = 1 if props.get("active", "0") == "1" else 0
        numeric_id = int(sid) if sid.isdigit() else 999
        return (in_use, station_match, dax_match, active_match, -numeric_id)

    best_id, best_props = max(slices.items(), key=score_slice)
    best_handle = _normalize_handle(best_props.get("client_handle", ""))
    resolved_station = handle_to_station.get(best_handle, station.strip())
    return best_id, best_props, resolved_station


def tune_flex_slice(
    host: str,
    port: int = 4992,
    dax_channel: int = 1,
    station: str = "",
    freq_mhz: float | None = None,
    mode: str | None = None,
    timeout: float = 5.0,
) -> dict[str, Any]:
    target_host = str(host or "").strip()
    if not target_host:
        raise FlexControlError("FlexRadio host IP is not known yet; wait for decoder connection or configure Radio Host")
    if freq_mhz is None and mode is None:
        raise FlexValidationError("Either freq_mhz or mode must be provided")

    clean_freq = normalize_freq_mhz(freq_mhz) if freq_mhz is not None else None
    clean_mode = normalize_radio_mode(mode) if mode is not None else None

    try:
        with _SmartSdrSession(target_host, int(port), timeout=timeout) as session:
            session.wait_handshake()
            code, msg = session.command("sub client all")
            if code != 0:
                raise FlexControlError(f"SmartSDR sub client failed (0x{code:x}): {msg}")
            code, msg = session.command("sub slice all", settle_seconds=0.15)
            if code != 0:
                raise FlexControlError(f"SmartSDR sub slice failed (0x{code:x}): {msg}")

            slice_id, props, resolved_station = _select_target_slice(
                session.clients,
                session.slices,
                dax_channel=int(dax_channel or 0),
                station=station or "",
            )

            client_handle = props.get("client_handle", "").strip()
            if client_handle:
                bind_id = client_handle if client_handle.startswith("0x") else f"0x{client_handle}"
                # SmartSDR multiFLEX requires client bind for non-GUI sessions on some firmware; ignore unsupported error.
                session.command(f"client bind client_id={bind_id}")

            if clean_freq is not None:
                code, msg = session.command(f"slice tune {slice_id} {clean_freq:.6f}")
                if code != 0:
                    raise FlexControlError(
                        f"SmartSDR slice tune {slice_id} -> {clean_freq:.6f} failed (0x{code:x}): {msg}"
                    )

            if clean_mode is not None:
                code, msg = session.command(f"slice s {slice_id} mode={clean_mode}")
                if code != 0:
                    raise FlexControlError(
                        f"SmartSDR slice mode {slice_id} -> {clean_mode} failed (0x{code:x}): {msg}"
                    )

            final_freq = clean_freq
            if final_freq is None:
                try:
                    final_freq = round(float(props.get("RF_frequency", "0")), 6) or None
                except ValueError:
                    final_freq = None

            final_mode = clean_mode or props.get("mode", "").strip().upper()
            return {
                "host": target_host,
                "port": int(port),
                "slice_id": slice_id,
                "slice_letter": _slice_letter(slice_id, props),
                "station": resolved_station,
                "dax_channel": int(props["dax"]) if str(props.get("dax", "")).isdigit() else dax_channel,
                "freq_mhz": final_freq,
                "mode": final_mode,
            }
    except OSError as exc:
        raise FlexControlError(f"Failed to connect to FlexRadio {target_host}:{port}: {exc}") from exc
