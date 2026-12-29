#!/usr/bin/env python3
"""ft8.rs FlexRadio Web UI server (port 7733).

Uses only Python standard library modules so it runs out of the box on Ubuntu
and Debian CLI servers without extra pip packages or Node/CDN dependencies.
"""

from __future__ import annotations

import argparse
from collections import deque
from datetime import datetime, timezone
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import re
import signal
import subprocess
import sys
import threading
import time
from typing import Any
from urllib.parse import parse_qs, urlparse

from dxcc import DxccLookup
from flexcontrol import (
    FlexControlError,
    FlexValidationError,
    normalize_antenna,
    normalize_freq_mhz,
    normalize_radio_mode,
    normalize_rfgain,
    query_flex_slice_state,
    tune_flex_slice,
)
from flexmeter import FlexMeterMonitor
from pskreporter import PskReporterClient, extract_ft8_spot, is_valid_callsign, is_valid_grid


class RadioControlLockedError(PermissionError):
    """Raised when frequency/mode write is attempted while Web freq control is locked."""

REPO_ROOT = Path(__file__).resolve().parent.parent
WEB_DIR = Path(__file__).resolve().parent
STATIC_DIR = WEB_DIR / "static"
DEFAULT_BINARY = REPO_ROOT / "target" / "release" / "ft8rs-cli"
DEFAULT_CONFIG_PATH = WEB_DIR / "config.json"

ALLOWED_STATIC_FILES = {
    "index.html": "text/html; charset=utf-8",
    "style.css": "text/css; charset=utf-8",
    "app.js": "application/javascript; charset=utf-8",
}

VALID_MODES = {"multiflex", "standalone"}
VALID_CHANNELS = {"mono", "left", "right", "mix"}
VALID_PROFILES = {"wsjtx", "wsjtx-plus", "jtdx", "hybrid", "dx"}

DEFAULT_CONFIG: dict[str, Any] = {
    "auto_start": True,
    "mode": "multiflex",
    "host": "",
    "port": 4992,
    "dax_channel": 1,
    "station": "",
    "freq_mhz": "",
    "ant": "ANT1",
    "channel": "mono",
    "udp_bind": "0.0.0.0:0",
    "profile": "wsjtx",
    "my_call": "",
    "my_grid": "",
    "his_call": "",
    "his_grid": "",
    "low": "",
    "high": "",
    "rx_frequency": "",
    "swl": False,
    "nagain": False,
    "jtdx_threads": "",
    "hybrid_experiment": False,
    "udp": False,
    "udp_host": "127.0.0.1",
    "udp_port": 2238,
    "pskr_enabled": False,
    "pskr_callsign": "",
    "pskr_locator": "",
    "pskr_antenna": "",
    "pskr_host": "report.pskreporter.info",
    "pskr_port": 4739,
    "pskr_interval_sec": 300,
    "pskr_fallback_freq_mhz": "",
}

DECODE_LINE_RE = re.compile(
    r"^(\d{6})\s+(-?\d+)\s+([+-]?\d+\.\d+)\s+(\d+)\s+(.+?)(?:\s+(exp|Pc|Pr|a[1-8]|ap))?$"
)
SLOT_DONE_RE = re.compile(r"^------ slot done:\s+(\d+) decodes ------$")
CONNECTED_RE = re.compile(
    r"^Connected to FlexRadio\s+(.*?)\(([^):]+):(\d+)\),\s+(.+?),\s+DAX\s+(\d+)\s+->\s+stream\s+(0x[0-9A-Fa-f]+)\s+on\s+UDP\s+:(\d+)$"
)
SLICE_UPDATE_RE = re.compile(
    r"^FlexRadio slice update:\s+slice\s+(\S*)\s+\(([\d.]+)\s+MHz\s+([A-Za-z0-9]+)\)\s+DAX\s+(\d+)$"
)


def parse_decode_line(line: str) -> dict[str, Any] | None:
    match = DECODE_LINE_RE.match(line.strip())
    if not match:
        return None
    utc, snr_s, dt_s, freq_s, msg, tag = match.groups()
    msg_clean = msg.strip()
    return {
        "utc": utc,
        "snr": int(snr_s),
        "dt": float(dt_s),
        "freq": int(freq_s),
        "msg": msg_clean,
        "tag": tag or "",
        "is_cq": msg_clean.startswith("CQ "),
    }


def parse_slot_line(line: str) -> int | None:
    match = SLOT_DONE_RE.match(line.strip())
    if not match:
        return None
    return int(match.group(1))


def parse_connected_line(line: str) -> dict[str, Any] | None:
    match = CONNECTED_RE.match(line.strip())
    if not match:
        return None
    label, host, port_s, mode_summary, dax_s, stream_id, udp_port_s = match.groups()
    slice_freq = ""
    slice_mode = ""
    station = ""
    st_match = re.search(r"station\s+'([^']+)'", mode_summary)
    if st_match:
        station = st_match.group(1)
    freq_match = re.search(r"\(([\d.]+)\s+MHz\s+([A-Za-z0-9]+)\)", mode_summary)
    if freq_match:
        slice_freq = freq_match.group(1)
        slice_mode = freq_match.group(2)
    return {
        "summary": line.strip(),
        "label": label.strip(),
        "host": host,
        "port": int(port_s),
        "mode_summary": mode_summary.strip(),
        "station": station,
        "slice_freq_mhz": slice_freq,
        "slice_mode": slice_mode,
        "dax_channel": int(dax_s),
        "stream_id": stream_id,
        "udp_port": int(udp_port_s),
    }


def parse_discover_output(text: str) -> list[dict[str, Any]]:
    radios: list[dict[str, Any]] = []
    current: dict[str, Any] | None = None

    for raw_line in text.splitlines():
        line = raw_line.rstrip()
        if not line.strip():
            continue

        if not raw_line.startswith(" "):
            if line.startswith("No FlexRadio discovered"):
                continue
            if line.startswith("FlexRadio "):
                host_port = line.split(" ", 1)[1].strip()
                ip, _, port_s = host_port.rpartition(":")
                current = {
                    "model": "FlexRadio",
                    "nickname": "",
                    "callsign": "",
                    "serial": "",
                    "version": "",
                    "ip": ip or host_port,
                    "port": int(port_s) if port_s.isdigit() else 4992,
                    "status": "Queried",
                    "stations": [],
                    "slices": [],
                }
                radios.append(current)
                continue

            # Example:
            # FLEX-6400 'Mount' callsign=BY5HB serial=... version=... ip=10.20.21.11:4992 status=Available
            nick_match = re.match(r"^(\S+)\s+'([^']*)'\s+(.*)$", line)
            if nick_match:
                model, nickname, rest = nick_match.groups()
            else:
                parts = line.split(None, 1)
                model = parts[0]
                nickname = ""
                rest = parts[1] if len(parts) > 1 else ""

            kv: dict[str, str] = {}
            for tok in rest.split():
                if "=" in tok:
                    k, v = tok.split("=", 1)
                    kv[k] = v

            ip_port = kv.get("ip", "")
            ip, _, port_s = ip_port.rpartition(":")
            current = {
                "model": model,
                "nickname": nickname,
                "callsign": kv.get("callsign", ""),
                "serial": kv.get("serial", ""),
                "version": kv.get("version", ""),
                "ip": ip or ip_port,
                "port": int(port_s) if port_s.isdigit() else 4992,
                "status": kv.get("status", ""),
                "stations": [],
                "slices": [],
            }
            radios.append(current)
            continue

        if current is None:
            continue

        stripped = line.strip()
        if stripped.startswith("Station:"):
            st_match = re.match(
                r"^Station:\s+'([^']*)'\s+program=(\S+)\s+handle=(\S+)\s+client_id=(\S+)",
                stripped,
            )
            if st_match:
                station, program, handle, client_id = st_match.groups()
                current["stations"].append(
                    {
                        "station": station,
                        "program": program,
                        "handle": handle,
                        "client_id": client_id,
                    }
                )
        elif stripped.startswith("Slice "):
            sl_match = re.match(
                r"^Slice\s+(\d+):\s+letter=(\S*)\s+freq=(\S+)\s+MHz\s+mode=(\S*)\s+dax=(\d+)\s+owner=(\S*)",
                stripped,
            )
            if sl_match:
                idx, letter, freq_mhz, mode, dax_s, owner = sl_match.groups()
                current["slices"].append(
                    {
                        "index": int(idx),
                        "letter": letter,
                        "freq_mhz": freq_mhz,
                        "mode": mode,
                        "dax": int(dax_s),
                        "owner": owner,
                    }
                )

    return radios


def _as_bool(val: Any, field: str) -> bool:
    if isinstance(val, bool):
        return val
    if isinstance(val, str):
        low = val.strip().lower()
        if low in {"true", "1", "yes", "on"}:
            return True
        if low in {"false", "0", "no", "off"}:
            return False
    raise ValueError(f"字段 {field} 必须为布尔值")


def _as_int(val: Any, field: str, lo: int, hi: int) -> int:
    try:
        num = int(str(val).strip())
    except (TypeError, ValueError):
        raise ValueError(f"字段 {field} 必须为 {lo}~{hi} 之间的整数") from None
    if not (lo <= num <= hi):
        raise ValueError(f"字段 {field} 超出范围（应为 {lo}~{hi}）")
    return num


def _opt_float_str(val: Any, field: str) -> str:
    s = "" if val is None else str(val).strip()
    if not s:
        return ""
    try:
        f = float(s)
    except ValueError:
        raise ValueError(f"字段 {field} 必须为有效数字") from None
    if not (abs(f) < 1e12) or f != f:
        raise ValueError(f"字段 {field} 必须为有限数字")
    return s


def validate_config(raw: dict[str, Any]) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValueError("配置必须是 JSON 对象")

    cfg = dict(DEFAULT_CONFIG)
    cfg["auto_start"] = _as_bool(raw.get("auto_start", cfg["auto_start"]), "auto_start")

    mode = str(raw.get("mode", cfg["mode"])).strip().lower()
    if mode not in VALID_MODES:
        raise ValueError("连接模式 mode 只能是 multiflex 或 standalone")
    cfg["mode"] = mode

    cfg["host"] = str(raw.get("host", "") or "").strip()
    cfg["port"] = _as_int(raw.get("port", cfg["port"]), "port", 1, 65535)
    cfg["dax_channel"] = _as_int(
        raw.get("dax_channel", cfg["dax_channel"]), "dax_channel", 1, 8
    )
    cfg["station"] = str(raw.get("station", "") or "").strip()

    freq_str = _opt_float_str(raw.get("freq_mhz", ""), "freq_mhz")
    if freq_str:
        freq_val = float(freq_str)
        if not (0.03 <= freq_val <= 54.0):
            raise ValueError("独立接收频率 freq_mhz 必须在 0.03~54.0 MHz 之间")
    if mode == "standalone" and not freq_str:
        raise ValueError("独立无头模式（standalone）必须填写接收频率 freq_mhz")
    cfg["freq_mhz"] = freq_str

    ant = str(raw.get("ant", cfg["ant"]) or "").strip().upper()
    cfg["ant"] = ant or "ANT1"

    channel = str(raw.get("channel", cfg["channel"])).strip().lower()
    if channel not in VALID_CHANNELS:
        raise ValueError("音频声道 channel 只能是 mono、left、right 或 mix")
    cfg["channel"] = channel

    udp_bind = str(raw.get("udp_bind", cfg["udp_bind"]) or "").strip()
    cfg["udp_bind"] = udp_bind or "0.0.0.0:0"

    profile = str(raw.get("profile", cfg["profile"])).strip().lower()
    if profile not in VALID_PROFILES:
        raise ValueError("解码器 profile 无效")
    cfg["profile"] = profile

    cfg["my_call"] = str(raw.get("my_call", "") or "").strip().upper()
    cfg["my_grid"] = str(raw.get("my_grid", "") or "").strip().upper()
    cfg["his_call"] = str(raw.get("his_call", "") or "").strip().upper()
    cfg["his_grid"] = str(raw.get("his_grid", "") or "").strip().upper()

    if profile == "dx" and not cfg["his_call"]:
        raise ValueError("选择 dx 解码模式时必须填写对方呼号（his_call）")

    low_str = _opt_float_str(raw.get("low", ""), "low")
    high_str = _opt_float_str(raw.get("high", ""), "high")
    rx_str = _opt_float_str(raw.get("rx_frequency", ""), "rx_frequency")
    low_val = float(low_str) if low_str else 100.0
    high_val = float(high_str) if high_str else 4000.0
    if low_val < 0 or high_val <= low_val or high_val > 6000:
        raise ValueError("解码频率范围无效（需满足 0 <= low < high <= 6000 Hz）")
    if rx_str:
        rx_val = float(rx_str)
        if not (low_val <= rx_val <= high_val):
            raise ValueError("RX 中心频率必须在解码频率范围 [low, high] 内")
    cfg["low"] = low_str
    cfg["high"] = high_str
    cfg["rx_frequency"] = rx_str

    cfg["swl"] = _as_bool(raw.get("swl", cfg["swl"]), "swl")
    cfg["nagain"] = _as_bool(raw.get("nagain", cfg["nagain"]), "nagain")

    threads_raw = str(raw.get("jtdx_threads", "") or "").strip()
    if threads_raw:
        cfg["jtdx_threads"] = str(_as_int(threads_raw, "jtdx_threads", 0, 24))
    else:
        cfg["jtdx_threads"] = ""

    cfg["hybrid_experiment"] = _as_bool(
        raw.get("hybrid_experiment", cfg["hybrid_experiment"]), "hybrid_experiment"
    )
    if cfg["hybrid_experiment"] and profile != "hybrid":
        raise ValueError("仅当解码模式为 hybrid 时才能启用实验分支（hybrid_experiment）")

    cfg["udp"] = _as_bool(raw.get("udp", cfg["udp"]), "udp")
    udp_host = str(raw.get("udp_host", cfg["udp_host"]) or "").strip()
    cfg["udp_host"] = udp_host or "127.0.0.1"
    cfg["udp_port"] = _as_int(raw.get("udp_port", cfg["udp_port"]), "udp_port", 1, 65535)

    cfg["pskr_enabled"] = _as_bool(
        raw.get("pskr_enabled", cfg["pskr_enabled"]), "pskr_enabled"
    )
    pskr_call = str(raw.get("pskr_callsign", "") or "").strip().upper()
    pskr_loc = str(raw.get("pskr_locator", "") or "").strip().upper()
    pskr_ant = str(raw.get("pskr_antenna", "") or "").strip()
    pskr_host = str(raw.get("pskr_host", cfg["pskr_host"]) or "").strip()
    pskr_port = _as_int(raw.get("pskr_port", cfg["pskr_port"]), "pskr_port", 1, 65535)
    pskr_interval = _as_int(
        raw.get("pskr_interval_sec", cfg["pskr_interval_sec"]),
        "pskr_interval_sec",
        60,
        900,
    )
    pskr_fallback = _opt_float_str(
        raw.get("pskr_fallback_freq_mhz", ""), "pskr_fallback_freq_mhz"
    )
    if pskr_fallback:
        fb_val = float(pskr_fallback)
        if not (0.03 <= fb_val <= 54.0):
            raise ValueError("备用中心频率 pskr_fallback_freq_mhz 必须在 0.03~54.0 MHz 之间")

    if len(pskr_ant) > 100:
        raise ValueError("天线描述长度不能超过 100 个字符")
    if pskr_call and not is_valid_callsign(pskr_call):
        raise ValueError("PSKReporter 接收台呼号格式无效（如 BY5HB）")
    if pskr_loc and not is_valid_grid(pskr_loc):
        raise ValueError("PSKReporter 接收台网格无效（需为 4 或 6 位 Maidenhead 网格，如 PM01）")
    if cfg["pskr_enabled"]:
        if not pskr_call:
            raise ValueError("启用 PSKReporter 上报时必须填写接收台呼号")
        if not pskr_loc:
            raise ValueError("启用 PSKReporter 上报时必须填写接收台网格（如 PM01）")

    cfg["pskr_callsign"] = pskr_call
    cfg["pskr_locator"] = pskr_loc
    cfg["pskr_antenna"] = pskr_ant
    cfg["pskr_host"] = pskr_host or "report.pskreporter.info"
    cfg["pskr_port"] = pskr_port
    cfg["pskr_interval_sec"] = pskr_interval
    cfg["pskr_fallback_freq_mhz"] = pskr_fallback

    return cfg


def build_cli_args(binary: Path, cfg: dict[str, Any]) -> list[str]:
    args = [str(binary), "flex"]
    if cfg["host"]:
        args.extend(["--host", cfg["host"]])
    if int(cfg["port"]) != 4992:
        args.extend(["--port", str(cfg["port"])])
    args.extend(["--dax-channel", str(cfg["dax_channel"])])

    if cfg["mode"] == "standalone":
        args.extend(["--freq", cfg["freq_mhz"], "--ant", cfg["ant"]])
    elif cfg["station"]:
        args.extend(["--station", cfg["station"]])

    if cfg["channel"] != "mono":
        args.extend(["--channel", cfg["channel"]])
    if cfg["udp_bind"] and cfg["udp_bind"] != "0.0.0.0:0":
        args.extend(["--udp-bind", cfg["udp_bind"]])

    args.extend(["--profile", cfg["profile"]])
    if cfg["my_call"]:
        args.extend(["--my-call", cfg["my_call"]])
    if cfg["my_grid"]:
        args.extend(["--my-grid", cfg["my_grid"]])
    if cfg["his_call"]:
        args.extend(["--his-call", cfg["his_call"]])
    if cfg["his_grid"]:
        args.extend(["--his-grid", cfg["his_grid"]])
    if cfg["low"]:
        args.extend(["--low", cfg["low"]])
    if cfg["high"]:
        args.extend(["--high", cfg["high"]])
    if cfg["rx_frequency"]:
        args.extend(["--rx-frequency", cfg["rx_frequency"]])
    if cfg["swl"]:
        args.append("--swl")
    if cfg["nagain"]:
        args.append("--nagain")
    if cfg["jtdx_threads"]:
        args.extend(["--jtdx-threads", cfg["jtdx_threads"]])
    if cfg["hybrid_experiment"]:
        args.append("--hybrid-experiment")

    if cfg["udp"]:
        args.extend(
            [
                "--udp",
                "--udp-host",
                cfg["udp_host"],
                "--udp-port",
                str(cfg["udp_port"]),
            ]
        )
    return args


def load_config(path: Path) -> dict[str, Any]:
    if not path.exists():
        cfg = dict(DEFAULT_CONFIG)
        save_config(path, cfg)
        return cfg
    data = json.loads(path.read_text(encoding="utf-8"))
    return validate_config(data)


def save_config(path: Path, cfg: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(cfg, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    os.replace(tmp, path)


class SSEHub:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._clients: list[queue.Queue[str]] = []

    def subscribe(self) -> queue.Queue[str]:
        q: queue.Queue[str] = queue.Queue(maxsize=256)
        with self._lock:
            self._clients.append(q)
        return q

    def unsubscribe(self, q: queue.Queue[str]) -> None:
        with self._lock:
            if q in self._clients:
                self._clients.remove(q)

    def has_clients(self) -> bool:
        with self._lock:
            return bool(self._clients)

    def broadcast(self, event_name: str, payload: Any) -> None:
        frame = f"event: {event_name}\ndata: {json.dumps(payload, ensure_ascii=False)}\n\n"
        with self._lock:
            clients = list(self._clients)
        for q in clients:
            try:
                q.put_nowait(frame)
            except queue.Full:
                try:
                    q.get_nowait()
                    q.put_nowait(frame)
                except queue.Empty:
                    pass
                except queue.Full:
                    pass


class DecoderManager:
    def __init__(self, binary: Path, config_path: Path, sse: SSEHub) -> None:
        self.binary = binary
        self.config_path = config_path
        self.sse = sse

        self._lock = threading.Lock()
        self._config = load_config(config_path)
        self._proc: subprocess.Popen[str] | None = None
        self._state = "stopped"
        self._manual_stop = False
        self._last_error = ""
        self._started_at: str | None = None
        self._active_args: list[str] = []
        self._connection: dict[str, Any] | None = None
        self._radio_state: dict[str, Any] | None = None
        self._freq_control_unlocked = False
        self._radio_refresh_lock = threading.Lock()
        self._radio_refresh_timer: threading.Timer | None = None

        self._decodes: deque[dict[str, Any]] = deque(maxlen=2000)
        self._slots: deque[dict[str, Any]] = deque(maxlen=200)
        self._logs: deque[dict[str, Any]] = deque(maxlen=200)

        self._next_decode_id = 1
        self._total_decodes = 0
        self._slots_completed = 0
        self._current_slot_utc = ""
        self._current_slot_count = 0
        self._last_slot_count = 0

        self._reconnect_cancel = threading.Event()
        self._shutting_down = False
        self.dxcc = DxccLookup()
        if self.dxcc.loaded_path:
            self._logs.append(
                {
                    "ts": datetime.now(timezone.utc).strftime("%H:%M:%S"),
                    "level": "system",
                    "message": f"已加载 DXCC 国家库: {self.dxcc.loaded_path} ({self.dxcc.entity_count} 个实体 / {len(self.dxcc.prefixes)} 条前缀)",
                }
            )
        self.pskr = PskReporterClient(
            software_name="ft8.rs-flex",
            on_log=self._append_log,
            on_status=self._emit_status,
        )
        self.pskr.update_config(self._config)
        self.meter = FlexMeterMonitor(on_update=self._on_meter_update)

    def _on_meter_update(self, payload: dict[str, Any]) -> None:
        if self.sse.has_clients():
            self.sse.broadcast("meter", payload)

    def _sync_meter_target(self) -> None:
        with self._lock:
            conn = dict(self._connection) if self._connection else None
            rs = dict(self._radio_state) if self._radio_state else None
            cfg = dict(self._config)
        if not conn:
            self.meter.configure("", 4992, "")
            return
        host = str(conn.get("host") or cfg.get("host") or "").strip()
        port = int(conn.get("port") or cfg.get("port") or 4992)
        slice_id = str((rs or {}).get("slice_id") or "0").strip()
        self.meter.configure(host, port, slice_id)

    def snapshot(self) -> dict[str, Any]:
        pskr_status = self.pskr.get_status()
        meter_status = self.meter.get_snapshot()
        with self._lock:
            return {
                "status": self._status_locked(pskr_status, meter_status),
                "config": dict(self._config),
                "decodes": list(self._decodes),
                "slots": list(self._slots),
                "logs": list(self._logs),
            }

    def get_status(self) -> dict[str, Any]:
        pskr_status = self.pskr.get_status()
        meter_status = self.meter.get_snapshot()
        with self._lock:
            return self._status_locked(pskr_status, meter_status)

    def get_decodes(self) -> dict[str, Any]:
        with self._lock:
            return {
                "decodes": list(self._decodes),
                "slots": list(self._slots),
                "total_decodes": self._total_decodes,
                "slots_completed": self._slots_completed,
                "current_slot_utc": self._current_slot_utc,
                "current_slot_count": self._current_slot_count,
                "last_slot_count": self._last_slot_count,
            }

    def get_logs(self) -> list[dict[str, Any]]:
        with self._lock:
            return list(self._logs)

    def get_config(self) -> dict[str, Any]:
        with self._lock:
            return dict(self._config)

    def update_config(self, raw: dict[str, Any], apply_now: bool) -> dict[str, Any]:
        validated = validate_config(raw)
        save_config(self.config_path, validated)
        with self._lock:
            self._config = validated
        self.pskr.update_config(validated)
        self._append_log("system", "配置已保存到 config.json")
        self._emit_status()
        if apply_now:
            self.restart()
        return validated

    def flush_pskr(self) -> tuple[bool, int, str]:
        return self.pskr.flush_now()

    def _radio_state_payload(self, result: dict[str, Any]) -> dict[str, Any]:
        return {
            "slice_id": result.get("slice_id", ""),
            "slice_letter": result.get("slice_letter", ""),
            "pan_id": result.get("pan_id", ""),
            "rxant": result.get("rxant", ""),
            "ant_list": list(result.get("ant_list") or []),
            "rfgain": result.get("rfgain"),
            "rfgain_info": dict(result.get("rfgain_info") or {}),
            "updated_at": datetime.now(timezone.utc).strftime("%H:%M:%SZ"),
        }

    def refresh_radio_state(self, silent: bool = False) -> dict[str, Any] | None:
        with self._lock:
            conn = dict(self._connection) if self._connection else {}
            cfg = dict(self._config)

        host = str(conn.get("host") or cfg.get("host") or "").strip()
        port = int(conn.get("port") or cfg.get("port") or 4992)
        dax_channel = int(conn.get("dax_channel") or cfg.get("dax_channel") or 1)
        station = str(conn.get("station") or cfg.get("station") or "").strip()
        if not host:
            if silent:
                return None
            raise FlexControlError("FlexRadio host IP is not known yet; wait for decoder connection or configure Radio Host")

        try:
            state = query_flex_slice_state(
                host=host,
                port=port,
                dax_channel=dax_channel,
                station=station,
            )
        except Exception:
            if silent:
                return None
            raise

        payload = self._radio_state_payload(state)
        with self._lock:
            self._radio_state = payload
            if self._connection is not None:
                if state.get("freq_mhz") is not None:
                    self._connection["slice_freq_mhz"] = f"{state['freq_mhz']:.6f}"
                if state.get("mode"):
                    self._connection["slice_mode"] = state["mode"]
        self._emit_status()
        self._sync_meter_target()
        return dict(payload)

    def _cancel_radio_refresh_timer_locked(self) -> None:
        timer = self._radio_refresh_timer
        if timer is not None:
            timer.cancel()
            self._radio_refresh_timer = None

    def _run_scheduled_radio_refresh(self) -> None:
        with self._lock:
            self._radio_refresh_timer = None
            shutting_down = self._shutting_down
        if shutting_down:
            return
        if not self._radio_refresh_lock.acquire(blocking=False):
            return
        try:
            self.refresh_radio_state(silent=True)
        finally:
            self._radio_refresh_lock.release()

    def _schedule_radio_state_refresh(self, delay: float = 0.0) -> None:
        if delay <= 0:
            with self._lock:
                self._cancel_radio_refresh_timer_locked()
            if not self._radio_refresh_lock.acquire(blocking=False):
                return

            def _worker() -> None:
                try:
                    self.refresh_radio_state(silent=True)
                finally:
                    self._radio_refresh_lock.release()

            threading.Thread(
                target=_worker, daemon=True, name="flex-state-refresh"
            ).start()
            return

        with self._lock:
            self._cancel_radio_refresh_timer_locked()
            timer = threading.Timer(delay, self._run_scheduled_radio_refresh)
            timer.daemon = True
            self._radio_refresh_timer = timer
            timer.start()

    def set_freq_control_unlocked(self, unlocked: bool) -> bool:
        value = bool(unlocked)
        with self._lock:
            self._freq_control_unlocked = value
        self._append_log(
            "system",
            "已解锁 Web 频率/波段/模式控制（请注意不要与主程序同时改频）"
            if value
            else "已锁定 Web 频率/波段/模式控制（仅跟随主程序显示）",
        )
        self._emit_status()
        return value

    def _require_freq_unlocked(self) -> None:
        with self._lock:
            unlocked = self._freq_control_unlocked
        if not unlocked:
            raise RadioControlLockedError(
                "频率与电台模式已锁定（仅跟随主程序）；如需由 Web 调频请先点击顶部解锁"
            )

    def _control_flex_slice(
        self,
        freq_mhz: Any = None,
        mode: Any = None,
        rxant: Any = None,
        rfgain: Any = None,
    ) -> dict[str, Any]:
        clean_freq = normalize_freq_mhz(freq_mhz) if freq_mhz is not None else None
        clean_mode = (
            normalize_radio_mode(mode)
            if mode is not None and str(mode).strip() != ""
            else None
        )
        clean_rxant = (
            normalize_antenna(rxant)
            if rxant is not None and str(rxant).strip() != ""
            else None
        )
        clean_rfgain = normalize_rfgain(rfgain) if rfgain is not None else None
        if (
            clean_freq is None
            and clean_mode is None
            and clean_rxant is None
            and clean_rfgain is None
        ):
            raise FlexValidationError("请提供 freq_mhz、mode、rxant 或 rfgain 参数")

        with self._lock:
            conn = dict(self._connection) if self._connection else {}
            cfg = dict(self._config)

        host = str(conn.get("host") or cfg.get("host") or "").strip()
        port = int(conn.get("port") or cfg.get("port") or 4992)
        dax_channel = int(conn.get("dax_channel") or cfg.get("dax_channel") or 1)
        station = str(conn.get("station") or cfg.get("station") or "").strip()

        result = tune_flex_slice(
            host=host,
            port=port,
            dax_channel=dax_channel,
            station=station,
            freq_mhz=clean_freq,
            mode=clean_mode,
            rxant=clean_rxant,
            rfgain=clean_rfgain,
        )

        radio_state = self._radio_state_payload(result)
        with self._lock:
            self._radio_state = radio_state
            if self._connection is not None:
                if result.get("freq_mhz") is not None:
                    self._connection["slice_freq_mhz"] = f"{result['freq_mhz']:.6f}"
                if result.get("mode"):
                    self._connection["slice_mode"] = result["mode"]

        parts: list[str] = []
        if clean_freq is not None:
            parts.append(f"频率 {clean_freq:.3f} MHz")
        if clean_mode is not None:
            parts.append(f"模式 {clean_mode}")
        if clean_rxant is not None:
            parts.append(f"接收天线 {clean_rxant}")
        if clean_rfgain is not None:
            parts.append(f"RF 增益 {clean_rfgain:+d} dB" if clean_rfgain > 0 else f"RF 增益 {clean_rfgain} dB")
        slice_desc = f"Slice {result.get('slice_letter') or result.get('slice_id')}"
        self._append_log("system", f"电台快捷控制 ({slice_desc}): " + " / ".join(parts))
        self._emit_status()
        self._sync_meter_target()
        return result

    def tune_radio(self, freq_mhz: Any, mode: Any = None) -> dict[str, Any]:
        self._require_freq_unlocked()
        if freq_mhz is None or str(freq_mhz).strip() == "":
            raise FlexValidationError("freq_mhz 不能为空")
        return self._control_flex_slice(freq_mhz=freq_mhz, mode=mode)

    def set_radio_mode(self, mode: Any) -> dict[str, Any]:
        self._require_freq_unlocked()
        if mode is None or str(mode).strip() == "":
            raise FlexValidationError("mode 不能为空")
        return self._control_flex_slice(freq_mhz=None, mode=mode)

    def set_radio_antenna(self, rxant: Any) -> dict[str, Any]:
        if rxant is None or str(rxant).strip() == "":
            raise FlexValidationError("rxant 不能为空")
        return self._control_flex_slice(rxant=rxant)

    def set_radio_rfgain(self, rfgain: Any) -> dict[str, Any]:
        if rfgain is None or str(rfgain).strip() == "":
            raise FlexValidationError("rfgain 不能为空")
        return self._control_flex_slice(rfgain=rfgain)

    def clear_decodes(self) -> None:
        with self._lock:
            self._decodes.clear()
            self._slots.clear()
            self._total_decodes = 0
            self._slots_completed = 0
            self._current_slot_count = 0
            self._last_slot_count = 0
        self.sse.broadcast("clear", {"ok": True})
        self._emit_status()

    def start_if_enabled(self) -> None:
        with self._lock:
            auto = bool(self._config.get("auto_start", True))
        if auto:
            try:
                self.start()
            except Exception as exc:
                self._append_log("error", f"自动启动失败: {exc}")

    def start(self) -> None:
        self._reconnect_cancel.set()
        with self._lock:
            if self._proc is not None and self._proc.poll() is None:
                return
            if not self.binary.exists():
                self._state = "error"
                self._last_error = f"未找到解码程序: {self.binary}"
                raise RuntimeError(self._last_error)

            self._manual_stop = False
            self._last_error = ""
            self._connection = None
            self._radio_state = None
            self._cancel_radio_refresh_timer_locked()
            cmd = build_cli_args(self.binary, self._config)
            self._active_args = cmd
            self._state = "starting"
            self._started_at = datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M:%SZ")
            proc = subprocess.Popen(
                cmd,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
            )
            self._proc = proc

        self._append_log("system", "启动解码进程: " + " ".join(cmd))
        self._emit_status()

        threading.Thread(
            target=self._read_stdout, args=(proc,), daemon=True, name="ft8rs-stdout"
        ).start()
        threading.Thread(
            target=self._read_stderr, args=(proc,), daemon=True, name="ft8rs-stderr"
        ).start()
        threading.Thread(
            target=self._watch_process, args=(proc,), daemon=True, name="ft8rs-watch"
        ).start()

    def stop(self) -> None:
        self._reconnect_cancel.set()
        with self._lock:
            self._manual_stop = True
            proc = self._proc
            if proc is None or proc.poll() is not None:
                self._proc = None
                self._state = "stopped"
                self._connection = None
                self._radio_state = None
                self._cancel_radio_refresh_timer_locked()
                proc = None
            else:
                self._state = "stopping"
        self.meter.configure("", 4992, "")
        self._emit_status()

        if proc is not None:
            try:
                proc.terminate()
                proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                proc.kill()
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass
            with self._lock:
                if self._proc is proc:
                    self._proc = None
                self._state = "stopped"
                self._connection = None
                self._radio_state = None
                self._cancel_radio_refresh_timer_locked()
            self._append_log("system", "解码进程已停止")
            self._emit_status()

    def restart(self) -> None:
        self.stop()
        self.start()

    def shutdown(self) -> None:
        self._shutting_down = True
        self.stop()
        self.meter.shutdown()
        self.pskr.shutdown()

    def _dial_freq_hz_locked(self) -> int:
        freq_s = ""
        if self._connection:
            freq_s = str(self._connection.get("slice_freq_mhz", "") or "").strip()
        if not freq_s and self._config.get("mode") == "standalone":
            freq_s = str(self._config.get("freq_mhz", "") or "").strip()
        if not freq_s:
            freq_s = str(self._config.get("pskr_fallback_freq_mhz", "") or "").strip()
        if not freq_s:
            return 0
        try:
            return int(round(float(freq_s) * 1_000_000))
        except ValueError:
            return 0

    def _status_locked(
        self, pskr_status: dict[str, Any], meter_status: dict[str, Any]
    ) -> dict[str, Any]:
        running = self._proc is not None and self._proc.poll() is None
        return {
            "state": self._state,
            "running": running,
            "pid": self._proc.pid if running and self._proc is not None else None,
            "started_at": self._started_at,
            "last_error": self._last_error,
            "connection": self._connection,
            "radio_state": dict(self._radio_state) if self._radio_state else None,
            "meter": meter_status,
            "freq_control_unlocked": self._freq_control_unlocked,
            "active_cmd": " ".join(self._active_args),
            "total_decodes": self._total_decodes,
            "slots_completed": self._slots_completed,
            "current_slot_utc": self._current_slot_utc,
            "current_slot_count": self._current_slot_count,
            "last_slot_count": self._last_slot_count,
            "server_utc": datetime.now(timezone.utc).strftime("%H:%M:%S"),
            "pskr": pskr_status,
            "profile": self._config.get("profile", "wsjtx"),
            "hybrid_experiment": bool(self._config.get("hybrid_experiment", False)),
        }

    def _emit_status(self) -> None:
        self.sse.broadcast("status", self.get_status())

    def _append_log(self, level: str, message: str) -> None:
        entry = {
            "ts": datetime.now(timezone.utc).strftime("%H:%M:%S"),
            "level": level,
            "message": message,
        }
        with self._lock:
            self._logs.append(entry)
        self.sse.broadcast("log", entry)

    def _read_stdout(self, proc: subprocess.Popen[str]) -> None:
        assert proc.stdout is not None
        try:
            for raw_line in proc.stdout:
                line = raw_line.rstrip("\r\n")
                if not line:
                    continue
                decoded = parse_decode_line(line)
                if decoded is not None:
                    spot = extract_ft8_spot(decoded["msg"])
                    callsign = spot[0] if spot is not None else ""
                    dxcc_info = self.dxcc.lookup(callsign) if callsign else None
                    decoded["callsign"] = callsign
                    decoded["country"] = dxcc_info["country"] if dxcc_info else ""
                    decoded["country_zh"] = dxcc_info["country_zh"] if dxcc_info else ""
                    decoded["continent"] = dxcc_info["continent"] if dxcc_info else ""
                    decoded["cq_zone"] = dxcc_info["cq_zone"] if dxcc_info else 0
                    decoded["itu_zone"] = dxcc_info["itu_zone"] if dxcc_info else 0
                    with self._lock:
                        decoded["id"] = self._next_decode_id
                        self._next_decode_id += 1
                        decoded["received_at"] = datetime.now(timezone.utc).strftime("%H:%M:%S")
                        if decoded["utc"] != self._current_slot_utc:
                            self._current_slot_utc = decoded["utc"]
                            self._current_slot_count = 0
                        self._current_slot_count += 1
                        self._total_decodes += 1
                        self._decodes.append(decoded)
                        dial_freq_hz = self._dial_freq_hz_locked()
                    self.pskr.record_decode(decoded, dial_freq_hz)
                    self.sse.broadcast("decode", decoded)
                    self._emit_status()
                    continue

                slot_count = parse_slot_line(line)
                if slot_count is not None:
                    with self._lock:
                        self._slots_completed += 1
                        self._last_slot_count = slot_count
                        slot_utc = self._current_slot_utc or datetime.now(timezone.utc).strftime(
                            "%H%M%S"
                        )
                        slot_info = {
                            "utc": slot_utc,
                            "count": slot_count,
                            "ts": datetime.now(timezone.utc).strftime("%H:%M:%S"),
                        }
                        self._slots.append(slot_info)
                        self._current_slot_count = 0
                    self.sse.broadcast("slot_done", slot_info)
                    self._emit_status()
                    continue

                self._append_log("stdout", line)
        except Exception as exc:
            self._append_log("error", f"读取 stdout 异常: {exc}")

    def _read_stderr(self, proc: subprocess.Popen[str]) -> None:
        assert proc.stderr is not None
        try:
            for raw_line in proc.stderr:
                line = raw_line.rstrip("\r\n")
                if not line:
                    continue
                conn = parse_connected_line(line)
                if conn is not None:
                    with self._lock:
                        if self._proc is proc:
                            self._connection = conn
                            self._state = "running"
                            self._last_error = ""
                    self._append_log("info", line)
                    self._emit_status()
                    self._sync_meter_target()
                    self._schedule_radio_state_refresh(delay=0.0)
                    continue

                slice_match = SLICE_UPDATE_RE.match(line.strip())
                if slice_match:
                    letter, freq_mhz, slice_mode, dax_s = slice_match.groups()
                    with self._lock:
                        if self._proc is proc and self._connection is not None:
                            self._connection["slice_freq_mhz"] = freq_mhz
                            self._connection["slice_mode"] = slice_mode
                            self._connection["dax_channel"] = int(dax_s)
                            station = self._connection.get("station", "")
                            if station:
                                self._connection["mode_summary"] = (
                                    f"station '{station}' slice {letter} ({freq_mhz} MHz {slice_mode})"
                                )
                            else:
                                self._connection["mode_summary"] = (
                                    f"slice {letter} ({freq_mhz} MHz {slice_mode})"
                                )
                    self._append_log("info", line)
                    self._emit_status()
                    self._schedule_radio_state_refresh(delay=1.5)
                else:
                    with self._lock:
                        if self._proc is proc and not self._manual_stop:
                            self._last_error = line
                    self._append_log("stderr", line)
        except Exception as exc:
            self._append_log("error", f"读取 stderr 异常: {exc}")

    def _watch_process(self, proc: subprocess.Popen[str]) -> None:
        rc = proc.wait()
        with self._lock:
            is_current = self._proc is proc
            manual = self._manual_stop or self._shutting_down
            auto_start = bool(self._config.get("auto_start", True))
            if is_current:
                self._proc = None
                self._connection = None
                self._radio_state = None
                self._cancel_radio_refresh_timer_locked()
                if manual:
                    self._state = "stopped"
                else:
                    self._state = "reconnecting" if auto_start else "error"
                    if not self._last_error:
                        self._last_error = f"解码进程异常退出 (exit={rc})"
            last_err = self._last_error

        if not is_current:
            return

        self.meter.configure("", 4992, "")
        if not manual:
            self._append_log("error", f"解码进程退出 (code={rc}): {last_err}")
        self._emit_status()

        if not manual and auto_start and not self._shutting_down:
            self._reconnect_cancel.clear()
            if not self._reconnect_cancel.wait(timeout=5.0):
                if not self._shutting_down:
                    try:
                        self.start()
                    except Exception as exc:
                        self._append_log("error", f"自动重连失败: {exc}")
                        self._emit_status()


def run_discovery(binary: Path, host: str, port: int) -> dict[str, Any]:
    if not binary.exists():
        raise RuntimeError(f"未找到解码程序: {binary}")
    cmd = [str(binary), "flex", "--list"]
    if host:
        cmd.extend(["--host", host, "--port", str(port)])
    proc = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=10.0,
    )
    if proc.returncode != 0:
        err_msg = (proc.stderr or proc.stdout or f"exit={proc.returncode}").strip()
        raise RuntimeError(err_msg)
    return {
        "radios": parse_discover_output(proc.stdout),
        "raw": proc.stdout,
    }


def make_handler(manager: DecoderManager) -> type[BaseHTTPRequestHandler]:
    class Ft8WebHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, format: str, *args: Any) -> None:
            # Suppress noisy per-request stderr logs under systemd.
            return

        def do_GET(self) -> None:
            parsed = urlparse(self.path)
            path = parsed.path

            if path == "/":
                self._serve_static("index.html")
                return

            if path.startswith("/static/"):
                name = path[len("/static/") :]
                self._serve_static(name)
                return

            if path == "/api/status":
                self._send_json(HTTPStatus.OK, manager.get_status())
                return

            if path == "/api/decodes":
                self._send_json(HTTPStatus.OK, manager.get_decodes())
                return

            if path == "/api/logs":
                self._send_json(HTTPStatus.OK, {"logs": manager.get_logs()})
                return

            if path == "/api/config":
                self._send_json(HTTPStatus.OK, manager.get_config())
                return

            if path == "/api/radio/state":
                qs = parse_qs(parsed.query)
                if qs.get("refresh", ["0"])[0].strip() in ("1", "true", "yes"):
                    try:
                        rs = manager.refresh_radio_state(silent=False)
                        self._send_json(
                            HTTPStatus.OK,
                            {"ok": True, "radio_state": rs, "status": manager.get_status()},
                        )
                    except FlexControlError as exc:
                        self._send_json(HTTPStatus.BAD_GATEWAY, {"error": str(exc)})
                    except Exception as exc:
                        self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})
                else:
                    st = manager.get_status()
                    self._send_json(
                        HTTPStatus.OK,
                        {"ok": True, "radio_state": st.get("radio_state"), "status": st},
                    )
                return

            if path == "/api/discover":
                qs = parse_qs(parsed.query)
                host = qs.get("host", [""])[0].strip()
                port_s = qs.get("port", ["4992"])[0].strip()
                try:
                    port = _as_int(port_s, "port", 1, 65535)
                    data = run_discovery(manager.binary, host, port)
                    self._send_json(HTTPStatus.OK, data)
                except ValueError as exc:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
                except Exception as exc:
                    self._send_json(HTTPStatus.BAD_GATEWAY, {"error": str(exc)})
                return

            if path == "/api/events":
                self._serve_sse()
                return

            self._send_json(HTTPStatus.NOT_FOUND, {"error": "Not found"})

        def do_POST(self) -> None:
            parsed = urlparse(self.path)
            path = parsed.path

            if path == "/api/config":
                body = self._read_json_body()
                if body is None:
                    return
                apply_now = bool(body.get("apply", True))
                cfg_payload = body.get("config", body)
                try:
                    saved = manager.update_config(cfg_payload, apply_now=apply_now)
                    self._send_json(
                        HTTPStatus.OK,
                        {"ok": True, "config": saved, "status": manager.get_status()},
                    )
                except ValueError as exc:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
                except Exception as exc:
                    self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})
                return

            if path == "/api/control":
                body = self._read_json_body()
                if body is None:
                    return
                action = str(body.get("action", "")).strip().lower()
                try:
                    if action == "start":
                        manager.start()
                    elif action == "stop":
                        manager.stop()
                    elif action == "restart":
                        manager.restart()
                    else:
                        self._send_json(
                            HTTPStatus.BAD_REQUEST,
                            {"error": "action 只能是 start、stop 或 restart"},
                        )
                        return
                    self._send_json(
                        HTTPStatus.OK, {"ok": True, "status": manager.get_status()}
                    )
                except Exception as exc:
                    self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})
                return

            if path == "/api/clear":
                manager.clear_decodes()
                self._send_json(HTTPStatus.OK, {"ok": True})
                return

            if path == "/api/pskr/flush":
                ok, sent_count, message = manager.flush_pskr()
                status_code = HTTPStatus.OK if ok else HTTPStatus.BAD_REQUEST
                self._send_json(
                    status_code,
                    {
                        "ok": ok,
                        "sent_count": sent_count,
                        "message": message,
                        "status": manager.get_status(),
                    },
                )
                return

            if path == "/api/radio/lock":
                body = self._read_json_body()
                if body is None:
                    return
                if "unlocked" not in body:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": "缺少 unlocked 参数"})
                    return
                try:
                    unlocked = _as_bool(body["unlocked"], "unlocked")
                    saved_unlocked = manager.set_freq_control_unlocked(unlocked)
                    self._send_json(
                        HTTPStatus.OK,
                        {
                            "ok": True,
                            "freq_control_unlocked": saved_unlocked,
                            "status": manager.get_status(),
                        },
                    )
                except ValueError as exc:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
                except Exception as exc:
                    self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})
                return

            if path == "/api/radio/tune":
                body = self._read_json_body()
                if body is None:
                    return
                try:
                    result = manager.tune_radio(body.get("freq_mhz"), body.get("mode"))
                    self._send_json(
                        HTTPStatus.OK,
                        {"ok": True, "result": result, "status": manager.get_status()},
                    )
                except RadioControlLockedError as exc:
                    self._send_json(HTTPStatus.FORBIDDEN, {"error": str(exc)})
                except ValueError as exc:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
                except FlexControlError as exc:
                    self._send_json(HTTPStatus.BAD_GATEWAY, {"error": str(exc)})
                except Exception as exc:
                    self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})
                return

            if path == "/api/radio/mode":
                body = self._read_json_body()
                if body is None:
                    return
                try:
                    result = manager.set_radio_mode(body.get("mode"))
                    self._send_json(
                        HTTPStatus.OK,
                        {"ok": True, "result": result, "status": manager.get_status()},
                    )
                except RadioControlLockedError as exc:
                    self._send_json(HTTPStatus.FORBIDDEN, {"error": str(exc)})
                except ValueError as exc:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
                except FlexControlError as exc:
                    self._send_json(HTTPStatus.BAD_GATEWAY, {"error": str(exc)})
                except Exception as exc:
                    self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})
                return

            if path == "/api/radio/antenna":
                body = self._read_json_body()
                if body is None:
                    return
                try:
                    rxant = body.get("rxant")
                    if rxant is None:
                        rxant = body.get("antenna")
                    result = manager.set_radio_antenna(rxant)
                    self._send_json(
                        HTTPStatus.OK,
                        {"ok": True, "result": result, "status": manager.get_status()},
                    )
                except ValueError as exc:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
                except FlexControlError as exc:
                    self._send_json(HTTPStatus.BAD_GATEWAY, {"error": str(exc)})
                except Exception as exc:
                    self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})
                return

            if path == "/api/radio/rfgain":
                body = self._read_json_body()
                if body is None:
                    return
                try:
                    result = manager.set_radio_rfgain(body.get("rfgain"))
                    self._send_json(
                        HTTPStatus.OK,
                        {"ok": True, "result": result, "status": manager.get_status()},
                    )
                except ValueError as exc:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
                except FlexControlError as exc:
                    self._send_json(HTTPStatus.BAD_GATEWAY, {"error": str(exc)})
                except Exception as exc:
                    self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})
                return

            self._send_json(HTTPStatus.NOT_FOUND, {"error": "Not found"})

        def _read_json_body(self) -> dict[str, Any] | None:
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                self._send_json(HTTPStatus.BAD_REQUEST, {"error": "Invalid Content-Length"})
                return None
            if length > 1_048_576:
                self._send_json(HTTPStatus.REQUEST_ENTITY_TOO_LARGE, {"error": "Payload too large"})
                return None
            raw = self.rfile.read(length) if length > 0 else b"{}"
            try:
                data = json.loads(raw.decode("utf-8"))
            except Exception:
                self._send_json(HTTPStatus.BAD_REQUEST, {"error": "无效的 JSON 请求体"})
                return None
            if not isinstance(data, dict):
                self._send_json(HTTPStatus.BAD_REQUEST, {"error": "JSON 请求体必须是对象"})
                return None
            return data

        def _serve_static(self, filename: str) -> None:
            ctype = ALLOWED_STATIC_FILES.get(filename)
            if ctype is None:
                self._send_json(HTTPStatus.NOT_FOUND, {"error": "Static file not found"})
                return
            target = STATIC_DIR / filename
            if not target.is_file():
                self._send_json(HTTPStatus.NOT_FOUND, {"error": "Static file missing"})
                return
            data = target.read_bytes()
            self.send_response(HTTPStatus.OK)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-cache")
            self.end_headers()
            self.wfile.write(data)

        def _send_json(self, status: HTTPStatus, payload: Any) -> None:
            data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(data)

        def _serve_sse(self) -> None:
            q = manager.sse.subscribe()
            try:
                self.send_response(HTTPStatus.OK)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "keep-alive")
                self.send_header("X-Accel-Buffering", "no")
                self.end_headers()

                snap = manager.snapshot()
                init_frame = (
                    f"event: snapshot\ndata: {json.dumps(snap, ensure_ascii=False)}\n\n"
                )
                self.wfile.write(init_frame.encode("utf-8"))
                self.wfile.flush()

                while True:
                    try:
                        frame = q.get(timeout=15.0)
                    except queue.Empty:
                        frame = ": ping\n\n"
                    self.wfile.write(frame.encode("utf-8"))
                    self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError, OSError):
                pass
            finally:
                manager.sse.unsubscribe(q)

    return Ft8WebHandler


class ReuseThreadingHTTPServer(ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True


def main() -> int:
    parser = argparse.ArgumentParser(description="ft8.rs FlexRadio Web UI server")
    parser.add_argument("--host", default="0.0.0.0", help="HTTP listen address")
    parser.add_argument("--port", type=int, default=7733, help="HTTP listen port")
    parser.add_argument(
        "--binary", type=Path, default=DEFAULT_BINARY, help="Path to ft8rs-cli binary"
    )
    parser.add_argument(
        "--config", type=Path, default=DEFAULT_CONFIG_PATH, help="Path to config.json"
    )
    args = parser.parse_args()

    sse = SSEHub()
    manager = DecoderManager(args.binary, args.config, sse)
    server = ReuseThreadingHTTPServer((args.host, args.port), make_handler(manager))

    def handle_signal(signum: int, _frame: Any) -> None:
        manager.shutdown()
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, handle_signal)
    signal.signal(signal.SIGINT, handle_signal)

    manager.start_if_enabled()
    print(
        f"ft8.rs Web UI listening on http://{args.host}:{args.port} (binary={args.binary})",
        flush=True,
    )
    try:
        server.serve_forever()
    finally:
        manager.shutdown()
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
