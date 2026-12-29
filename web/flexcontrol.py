#!/usr/bin/env python3
"""Minimal SmartSDR TCP control client for switching FlexRadio slice frequency and mode."""

from __future__ import annotations

import math
import re
import shlex
import socket
import time
from typing import Any

VALID_RADIO_MODES = ("DIGU", "USB", "LSB", "DIGL", "CW", "AM", "FM")
DEFAULT_ANTENNAS = ("ANT1", "ANT2", "RX_A", "XVTA")
DEFAULT_RFGAIN_INFO: dict[str, Any] = {
    "low": -8,
    "high": 32,
    "step": 8,
    "markers": [0, 16, 32],
    "values": [-8, 0, 8, 16, 24, 32],
}
MIN_RFGAIN_DB = -40
MAX_RFGAIN_DB = 60
ANTENNA_RE = re.compile(r"^[A-Z0-9_/-]{1,24}$")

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


def normalize_antenna(antenna: Any) -> str:
    value = str(antenna or "").strip().upper()
    if not value or not ANTENNA_RE.match(value):
        raise FlexValidationError(f"Invalid RX antenna: {antenna!r}")
    return value


def normalize_rfgain(rfgain: Any) -> int:
    if isinstance(rfgain, bool) or rfgain is None:
        raise FlexValidationError(f"Invalid RF gain: {rfgain!r}")
    raw = str(rfgain).strip()
    if not raw:
        raise FlexValidationError("RF gain cannot be empty")
    try:
        num = float(raw)
    except ValueError as exc:
        raise FlexValidationError(f"Invalid RF gain: {rfgain!r}") from exc
    if not math.isfinite(num) or not num.is_integer():
        raise FlexValidationError(f"RF gain must be an integer dB value, got {rfgain!r}")
    iv = int(num)
    if iv < MIN_RFGAIN_DB or iv > MAX_RFGAIN_DB:
        raise FlexValidationError(
            f"RF gain must be between {MIN_RFGAIN_DB} and {MAX_RFGAIN_DB} dB, got {iv}"
        )
    return iv


def _parse_ant_list(raw: str) -> list[str]:
    result: list[str] = []
    seen: set[str] = set()
    for part in str(raw or "").split(","):
        ant = part.strip().upper()
        if ant and ant not in seen:
            seen.add(ant)
            result.append(ant)
    return result


def _parse_rfgain_int(raw: Any) -> int | None:
    if raw is None:
        return None
    s = str(raw).strip()
    if not s:
        return None
    try:
        return int(round(float(s)))
    except ValueError:
        return None


def _parse_rfgain_info(
    msg: str, current_rfgain: int | None = None
) -> tuple[dict[str, Any], bool]:
    from_radio = False
    info: dict[str, Any] = {
        "low": DEFAULT_RFGAIN_INFO["low"],
        "high": DEFAULT_RFGAIN_INFO["high"],
        "step": DEFAULT_RFGAIN_INFO["step"],
        "markers": list(DEFAULT_RFGAIN_INFO["markers"]),
        "values": list(DEFAULT_RFGAIN_INFO["values"]),
    }
    raw = str(msg or "").strip()
    if raw:
        nums: list[int] = []
        valid = True
        for part in raw.split(","):
            token = part.strip()
            if not token:
                continue
            try:
                nums.append(int(token))
            except ValueError:
                valid = False
                break
        if (
            valid
            and len(nums) >= 3
            and nums[2] > 0
            and nums[0] <= nums[1]
            and (nums[1] - nums[0]) // nums[2] <= 100
        ):
            low, high, step = nums[0], nums[1], nums[2]
            info = {
                "low": low,
                "high": high,
                "step": step,
                "markers": nums[3:],
                "values": list(range(low, high + 1, step)),
            }
            from_radio = True

    if current_rfgain is not None and current_rfgain not in info["values"]:
        info["values"] = sorted(info["values"] + [current_rfgain])
    return info, from_radio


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
        self.pans: dict[str, dict[str, str]] = {}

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
        elif kind == "display" and len(tokens) >= 3 and tokens[1] == "pan":
            pan_id = tokens[2]
            norm_pan = _normalize_handle(pan_id)
            pan_props = _parse_kv_tokens(tokens[3:])
            entry = self.pans.setdefault(norm_pan, {"raw_id": pan_id})
            entry.update(pan_props)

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


def _extract_state(
    session: _SmartSdrSession,
    host: str,
    port: int,
    dax_channel: int,
    slice_id: str,
    resolved_station: str,
    rfgain_info_msg: str = "",
) -> dict[str, Any]:
    props = session.slices.get(slice_id, {})
    pan_raw = props.get("pan", "").strip()
    pan_props = session.pans.get(_normalize_handle(pan_raw), {}) if pan_raw else {}

    freq_mhz: float | None = None
    try:
        parsed_freq = float(props.get("RF_frequency", "0"))
        if math.isfinite(parsed_freq) and parsed_freq > 0:
            freq_mhz = round(parsed_freq, 6)
    except ValueError:
        freq_mhz = None

    mode = props.get("mode", "").strip().upper()
    rxant = (props.get("rxant") or pan_props.get("rxant") or "").strip().upper()
    ant_list = _parse_ant_list(props.get("ant_list") or pan_props.get("ant_list") or "")
    rfgain = _parse_rfgain_int(props.get("rfgain"))
    if rfgain is None:
        rfgain = _parse_rfgain_int(pan_props.get("rfgain"))
    rfgain_info, _ = _parse_rfgain_info(rfgain_info_msg, rfgain)

    return {
        "host": host,
        "port": int(port),
        "slice_id": slice_id,
        "slice_letter": _slice_letter(slice_id, props),
        "pan_id": pan_raw,
        "station": resolved_station,
        "dax_channel": int(props["dax"]) if str(props.get("dax", "")).isdigit() else dax_channel,
        "freq_mhz": freq_mhz,
        "mode": mode,
        "rxant": rxant,
        "ant_list": ant_list,
        "rfgain": rfgain,
        "rfgain_info": rfgain_info,
    }


def query_flex_slice_state(
    host: str,
    port: int = 4992,
    dax_channel: int = 1,
    station: str = "",
    timeout: float = 5.0,
) -> dict[str, Any]:
    target_host = str(host or "").strip()
    if not target_host:
        raise FlexControlError("FlexRadio host IP is not known yet; wait for decoder connection or configure Radio Host")

    try:
        with _SmartSdrSession(target_host, int(port), timeout=timeout) as session:
            session.wait_handshake()
            code, msg = session.command("sub client all")
            if code != 0:
                raise FlexControlError(f"SmartSDR sub client failed (0x{code:x}): {msg}")
            code, msg = session.command("sub slice all")
            if code != 0:
                raise FlexControlError(f"SmartSDR sub slice failed (0x{code:x}): {msg}")
            code, msg = session.command("sub pan all", settle_seconds=0.15)
            if code != 0:
                session.drain_status(0.15)

            slice_id, props, resolved_station = _select_target_slice(
                session.clients,
                session.slices,
                dax_channel=int(dax_channel or 0),
                station=station or "",
            )

            pan_raw = props.get("pan", "").strip()
            rfgain_info_msg = ""
            if pan_raw:
                info_code, info_msg = session.command(f"display pan rfgain_info {pan_raw}")
                if info_code == 0:
                    rfgain_info_msg = info_msg

            return _extract_state(
                session=session,
                host=target_host,
                port=int(port),
                dax_channel=int(dax_channel or 1),
                slice_id=slice_id,
                resolved_station=resolved_station,
                rfgain_info_msg=rfgain_info_msg,
            )
    except OSError as exc:
        raise FlexControlError(f"Failed to connect to FlexRadio {target_host}:{port}: {exc}") from exc


def tune_flex_slice(
    host: str,
    port: int = 4992,
    dax_channel: int = 1,
    station: str = "",
    freq_mhz: float | None = None,
    mode: str | None = None,
    rxant: str | None = None,
    rfgain: int | None = None,
    timeout: float = 5.0,
) -> dict[str, Any]:
    target_host = str(host or "").strip()
    if not target_host:
        raise FlexControlError("FlexRadio host IP is not known yet; wait for decoder connection or configure Radio Host")
    if freq_mhz is None and mode is None and rxant is None and rfgain is None:
        raise FlexValidationError("At least one of freq_mhz, mode, rxant, or rfgain must be provided")

    clean_freq = normalize_freq_mhz(freq_mhz) if freq_mhz is not None else None
    clean_mode = normalize_radio_mode(mode) if mode is not None else None
    clean_rxant = normalize_antenna(rxant) if rxant is not None else None
    clean_rfgain = normalize_rfgain(rfgain) if rfgain is not None else None

    try:
        with _SmartSdrSession(target_host, int(port), timeout=timeout) as session:
            session.wait_handshake()
            code, msg = session.command("sub client all")
            if code != 0:
                raise FlexControlError(f"SmartSDR sub client failed (0x{code:x}): {msg}")
            code, msg = session.command("sub slice all")
            if code != 0:
                raise FlexControlError(f"SmartSDR sub slice failed (0x{code:x}): {msg}")
            code, msg = session.command("sub pan all", settle_seconds=0.15)
            if code != 0:
                session.drain_status(0.15)

            slice_id, props, resolved_station = _select_target_slice(
                session.clients,
                session.slices,
                dax_channel=int(dax_channel or 0),
                station=station or "",
            )

            pan_raw = props.get("pan", "").strip()
            pan_props = session.pans.get(_normalize_handle(pan_raw), {}) if pan_raw else {}
            live_ant_list = _parse_ant_list(props.get("ant_list") or pan_props.get("ant_list") or "")

            rfgain_info_msg = ""
            if pan_raw:
                info_code, info_msg = session.command(f"display pan rfgain_info {pan_raw}")
                if info_code == 0:
                    rfgain_info_msg = info_msg
            rfgain_info, rfgain_from_radio = _parse_rfgain_info(rfgain_info_msg)

            if clean_rxant is not None and live_ant_list and clean_rxant not in live_ant_list:
                raise FlexValidationError(
                    f"Unsupported RX antenna: {clean_rxant}. Available: {', '.join(live_ant_list)}"
                )

            if clean_rfgain is not None and rfgain_from_radio and rfgain_info["values"]:
                if clean_rfgain not in rfgain_info["values"]:
                    allowed = ", ".join(str(v) for v in rfgain_info["values"])
                    raise FlexValidationError(
                        f"Unsupported RF gain: {clean_rfgain} dB. Allowed: {allowed}"
                    )

            pre_state = _extract_state(
                session=session,
                host=target_host,
                port=int(port),
                dax_channel=int(dax_channel or 1),
                slice_id=slice_id,
                resolved_station=resolved_station,
                rfgain_info_msg=rfgain_info_msg,
            )

            client_handle = props.get("client_handle", "").strip()
            if client_handle:
                c_props = session.clients.get(_normalize_handle(client_handle), {})
                client_uuid = c_props.get("client_id", "").strip()
                if client_uuid:
                    bind_id = client_uuid
                else:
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
                code, msg = session.command(f"slice set {slice_id} mode={clean_mode}")
                if code != 0:
                    raise FlexControlError(
                        f"SmartSDR slice mode {slice_id} -> {clean_mode} failed (0x{code:x}): {msg}"
                    )

            if clean_rxant is not None:
                code, msg = session.command(f"slice set {slice_id} rxant={clean_rxant}")
                if code != 0:
                    raise FlexControlError(
                        f"SmartSDR slice rxant {slice_id} -> {clean_rxant} failed (0x{code:x}): {msg}"
                    )

            if clean_rfgain is not None:
                gain_ok = False
                last_err = ""
                if pan_raw:
                    code, msg = session.command(f"display pan set {pan_raw} rfgain={clean_rfgain}")
                    if code == 0:
                        gain_ok = True
                    else:
                        last_err = f"display pan set {pan_raw} rfgain={clean_rfgain} failed (0x{code:x}): {msg}"
                if not gain_ok:
                    code, msg = session.command(f"slice set {slice_id} rfgain={clean_rfgain}")
                    if code != 0:
                        detail = f"slice set {slice_id} rfgain={clean_rfgain} failed (0x{code:x}): {msg}"
                        raise FlexControlError(f"SmartSDR {last_err + '; ' if last_err else ''}{detail}")

            session.drain_status(0.20)

            if pan_raw and (clean_freq is not None or clean_rxant is not None):
                info_code, info_msg = session.command(f"display pan rfgain_info {pan_raw}")
                if info_code == 0:
                    rfgain_info_msg = info_msg

            state = _extract_state(
                session=session,
                host=target_host,
                port=int(port),
                dax_channel=int(dax_channel or 1),
                slice_id=slice_id,
                resolved_station=resolved_station,
                rfgain_info_msg=rfgain_info_msg,
            )
            if clean_freq is not None and state["freq_mhz"] in (None, pre_state["freq_mhz"]):
                state["freq_mhz"] = clean_freq
            if clean_mode is not None and state["mode"] in ("", pre_state["mode"]):
                state["mode"] = clean_mode
            if clean_rxant is not None and state["rxant"] in ("", pre_state["rxant"]):
                state["rxant"] = clean_rxant
            if clean_rfgain is not None and state["rfgain"] in (None, pre_state["rfgain"]):
                state["rfgain"] = clean_rfgain
            return state
    except OSError as exc:
        raise FlexControlError(f"Failed to connect to FlexRadio {target_host}:{port}: {exc}") from exc
