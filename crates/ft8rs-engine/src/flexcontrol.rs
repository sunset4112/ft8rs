//! SmartSDR TCP control client for querying and tuning FlexRadio slices.

use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub const VALID_RADIO_MODES: [&str; 7] = ["DIGU", "USB", "LSB", "DIGL", "CW", "AM", "FM"];
pub const DEFAULT_ANTENNAS: [&str; 4] = ["ANT1", "ANT2", "RX_A", "XVTA"];

pub const MIN_FREQ_MHZ: f64 = 0.03;
pub const MAX_FREQ_MHZ: f64 = 60.0;
pub const MIN_RFGAIN_DB: i32 = -40;
pub const MAX_RFGAIN_DB: i32 = 60;

#[derive(Clone, Copy, Debug)]
pub struct Ft8Band {
    pub band: &'static str,
    pub freq_mhz: f64,
}

pub const FT8_BANDS: [Ft8Band; 11] = [
    Ft8Band {
        band: "160m",
        freq_mhz: 1.840,
    },
    Ft8Band {
        band: "80m",
        freq_mhz: 3.573,
    },
    Ft8Band {
        band: "60m",
        freq_mhz: 5.357,
    },
    Ft8Band {
        band: "40m",
        freq_mhz: 7.074,
    },
    Ft8Band {
        band: "30m",
        freq_mhz: 10.136,
    },
    Ft8Band {
        band: "20m",
        freq_mhz: 14.074,
    },
    Ft8Band {
        band: "17m",
        freq_mhz: 18.100,
    },
    Ft8Band {
        band: "15m",
        freq_mhz: 21.074,
    },
    Ft8Band {
        band: "12m",
        freq_mhz: 24.915,
    },
    Ft8Band {
        band: "10m",
        freq_mhz: 28.074,
    },
    Ft8Band {
        band: "6m",
        freq_mhz: 50.313,
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RfgainInfo {
    pub low: i32,
    pub high: i32,
    pub step: i32,
    pub markers: Vec<i32>,
    pub values: Vec<i32>,
}

impl Default for RfgainInfo {
    fn default() -> Self {
        Self {
            low: -8,
            high: 32,
            step: 8,
            markers: vec![0, 16, 32],
            values: vec![-8, 0, 8, 16, 24, 32],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FlexSliceControlState {
    pub host: String,
    pub port: u16,
    pub slice_id: String,
    pub slice_letter: String,
    pub pan_id: String,
    pub station: String,
    pub dax_channel: u8,
    pub freq_mhz: Option<f64>,
    pub mode: String,
    pub rxant: String,
    pub ant_list: Vec<String>,
    pub rfgain: Option<i32>,
    pub rfgain_info: RfgainInfo,
}

#[derive(Clone, Debug, Default)]
pub struct FlexSliceControlRequest {
    pub host: String,
    pub port: u16,
    pub dax_channel: u8,
    pub station: String,
    pub freq_mhz: Option<f64>,
    pub mode: Option<String>,
    pub rxant: Option<String>,
    pub rfgain: Option<i32>,
}

pub fn normalize_radio_mode(mode: &str) -> Result<String, String> {
    let val = mode.trim().to_ascii_uppercase();
    if VALID_RADIO_MODES.contains(&val.as_str()) {
        Ok(val)
    } else {
        Err(format!(
            "Unsupported radio mode: '{}'. Allowed: {}",
            val,
            VALID_RADIO_MODES.join(", ")
        ))
    }
}

pub fn normalize_freq_mhz(freq_mhz: f64) -> Result<f64, String> {
    if !freq_mhz.is_finite() || !(MIN_FREQ_MHZ..=MAX_FREQ_MHZ).contains(&freq_mhz) {
        return Err(format!(
            "Frequency MHz must be between {MIN_FREQ_MHZ} and {MAX_FREQ_MHZ}, got {freq_mhz}"
        ));
    }
    Ok((freq_mhz * 1_000_000.0).round() / 1_000_000.0)
}

pub fn normalize_antenna(antenna: &str) -> Result<String, String> {
    let val = antenna.trim().to_ascii_uppercase();
    if val.is_empty()
        || val.len() > 24
        || !val
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'_' | b'/' | b'-'))
    {
        return Err(format!("Invalid RX antenna: '{antenna}'"));
    }
    Ok(val)
}

pub fn normalize_rfgain(rfgain: i32) -> Result<i32, String> {
    if !(MIN_RFGAIN_DB..=MAX_RFGAIN_DB).contains(&rfgain) {
        return Err(format!(
            "RF gain must be between {MIN_RFGAIN_DB} and {MAX_RFGAIN_DB} dB, got {rfgain}"
        ));
    }
    Ok(rfgain)
}

fn parse_ant_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in raw.split(',') {
        let ant = part.trim().to_ascii_uppercase();
        if !ant.is_empty() && seen.insert(ant.clone()) {
            out.push(ant);
        }
    }
    out
}

fn parse_rfgain_int(raw: Option<&str>) -> Option<i32> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| v.round() as i32)
}

pub(crate) fn parse_rfgain_info(msg: &str, current_rfgain: Option<i32>) -> (RfgainInfo, bool) {
    let mut from_radio = false;
    let mut info = RfgainInfo::default();
    let raw = msg.trim();
    if !raw.is_empty() {
        let mut nums = Vec::new();
        let mut valid = true;
        for part in raw.split(',') {
            let tok = part.trim();
            if tok.is_empty() {
                continue;
            }
            match tok.parse::<i32>() {
                Ok(v) => nums.push(v),
                Err(_) => {
                    valid = false;
                    break;
                }
            }
        }
        if valid
            && nums.len() >= 3
            && nums[2] > 0
            && nums[0] <= nums[1]
            && (nums[1] - nums[0]) / nums[2] <= 100
        {
            let (low, high, step) = (nums[0], nums[1], nums[2]);
            let mut values = Vec::new();
            let mut cur = low;
            while cur <= high {
                values.push(cur);
                cur += step;
            }
            info = RfgainInfo {
                low,
                high,
                step,
                markers: nums[3..].to_vec(),
                values,
            };
            from_radio = true;
        }
    }
    if let Some(cur) = current_rfgain {
        if !info.values.contains(&cur) {
            info.values.push(cur);
            info.values.sort_unstable();
        }
    }
    (info, from_radio)
}

fn split_smartsdr_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;

    for ch in text.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn parse_kv_tokens(tokens: &[String]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for tok in tokens {
        if let Some((k, v)) = tok.split_once('=') {
            map.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    map
}

fn normalize_handle(handle: &str) -> String {
    let raw = handle.trim().to_ascii_lowercase();
    let stripped = raw.strip_prefix("0x").unwrap_or(&raw);
    let trimmed = stripped.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn slice_letter(slice_id: &str, props: &HashMap<String, String>) -> String {
    if let Some(letter) = props
        .get("index_letter")
        .or_else(|| props.get("slice_letter"))
        .filter(|s| !s.is_empty())
    {
        return letter.clone();
    }
    if let Ok(idx) = slice_id.parse::<u8>() {
        if idx < 26 {
            return ((b'A' + idx) as char).to_string();
        }
    }
    slice_id.to_owned()
}

struct SmartSdrSession {
    host: String,
    port: u16,
    timeout: Duration,
    sock: TcpStream,
    buf: String,
    seq: u32,
    handle: String,
    clients: HashMap<String, HashMap<String, String>>,
    slices: HashMap<String, HashMap<String, String>>,
    pans: HashMap<String, HashMap<String, String>>,
}

impl SmartSdrSession {
    fn connect(host: &str, port: u16, timeout: Duration) -> Result<Self, String> {
        let addr = (host, port)
            .to_socket_addrs()
            .map_err(|err| format!("Failed to resolve FlexRadio {host}:{port}: {err}"))?
            .next()
            .ok_or_else(|| format!("No address resolved for FlexRadio {host}:{port}"))?;
        let sock = TcpStream::connect_timeout(&addr, timeout)
            .map_err(|err| format!("Failed to connect to FlexRadio {host}:{port}: {err}"))?;
        let _ = sock.set_nodelay(true);
        let _ = sock.set_read_timeout(Some(timeout));
        let _ = sock.set_write_timeout(Some(timeout));
        Ok(Self {
            host: host.to_owned(),
            port,
            timeout,
            sock,
            buf: String::new(),
            seq: 0,
            handle: String::new(),
            clients: HashMap::new(),
            slices: HashMap::new(),
            pans: HashMap::new(),
        })
    }

    fn read_line(&mut self, deadline: Instant) -> Result<String, String> {
        let mut chunk = [0u8; 4096];
        while !self.buf.contains('\n') {
            let now = Instant::now();
            if now >= deadline {
                return Err(format!(
                    "Timed out waiting for SmartSDR response from {}:{}",
                    self.host, self.port
                ));
            }
            let _ = self.sock.set_read_timeout(Some(deadline - now));
            match self.sock.read(&mut chunk) {
                Ok(0) => {
                    return Err(format!(
                        "SmartSDR connection closed by {}:{}",
                        self.host, self.port
                    ));
                }
                Ok(n) => {
                    self.buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "Timed out reading SmartSDR response from {}:{}",
                            self.host, self.port
                        ));
                    }
                }
                Err(err) => {
                    return Err(format!(
                        "SmartSDR TCP read error from {}:{}: {err}",
                        self.host, self.port
                    ));
                }
            }
        }
        let pos = self.buf.find('\n').unwrap();
        let line = self.buf[..pos].trim_end_matches('\r').to_owned();
        self.buf.drain(..=pos);
        Ok(line)
    }

    fn process_status_line(&mut self, line: &str) {
        if !line.starts_with('S') {
            return;
        }
        let Some((_, body)) = line.split_once('|') else {
            return;
        };
        let tokens = split_smartsdr_tokens(body.trim());
        if tokens.len() < 2 {
            return;
        }
        match tokens[0].as_str() {
            "client" => {
                let obj_id = &tokens[1];
                let norm_id = normalize_handle(obj_id);
                let props = parse_kv_tokens(&tokens[2..]);
                let entry = self.clients.entry(norm_id).or_insert_with(|| {
                    let mut m = HashMap::new();
                    m.insert("raw_id".to_owned(), obj_id.clone());
                    m
                });
                entry.extend(props);
            }
            "slice" => {
                let obj_id = &tokens[1];
                let props = parse_kv_tokens(&tokens[2..]);
                let entry = self.slices.entry(obj_id.clone()).or_insert_with(|| {
                    let mut m = HashMap::new();
                    m.insert("slice_id".to_owned(), obj_id.clone());
                    m
                });
                entry.extend(props);
            }
            "display" if tokens.len() >= 3 && tokens[1] == "pan" => {
                let pan_id = &tokens[2];
                let norm_pan = normalize_handle(pan_id);
                let props = parse_kv_tokens(&tokens[3..]);
                let entry = self.pans.entry(norm_pan).or_insert_with(|| {
                    let mut m = HashMap::new();
                    m.insert("raw_id".to_owned(), pan_id.clone());
                    m
                });
                entry.extend(props);
            }
            _ => {}
        }
    }

    fn wait_handshake(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + self.timeout;
        while Instant::now() < deadline {
            let line = self.read_line(deadline)?;
            if let Some(rest) = line.strip_prefix('H') {
                if !rest.trim().is_empty() {
                    self.handle = rest.trim().to_owned();
                    return Ok(());
                }
            }
            self.process_status_line(&line);
        }
        Err(format!(
            "SmartSDR handshake did not return session handle from {}:{}",
            self.host, self.port
        ))
    }

    fn command(&mut self, cmd: &str, settle: Duration) -> Result<(u32, String), String> {
        self.seq += 1;
        let seq = self.seq;
        let payload = format!("C{seq}|{cmd}\n");
        self.sock
            .write_all(payload.as_bytes())
            .and_then(|()| self.sock.flush())
            .map_err(|err| format!("Failed sending SmartSDR command '{cmd}': {err}"))?;

        let deadline = Instant::now() + self.timeout;
        let prefix = format!("R{seq}|");
        loop {
            let line = self.read_line(deadline)?;
            if let Some(rest) = line.strip_prefix(&prefix) {
                let mut parts = rest.splitn(2, '|');
                let code_str = parts.next().unwrap_or("1").trim();
                let msg = parts.next().unwrap_or("").trim().to_owned();
                let code = u32::from_str_radix(code_str, 16).unwrap_or(1);
                if !settle.is_zero() {
                    self.drain_status(settle);
                }
                return Ok((code, msg));
            }
            self.process_status_line(&line);
        }
    }

    fn drain_status(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        let mut chunk = [0u8; 4096];
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let _ = self.sock.set_read_timeout(Some(deadline - now));
            match self.sock.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    self.buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
                    while let Some(pos) = self.buf.find('\n') {
                        let line = self.buf[..pos].trim_end_matches('\r').to_owned();
                        self.buf.drain(..=pos);
                        self.process_status_line(&line);
                    }
                }
                Err(_) => break,
            }
        }
    }
}

fn select_target_slice(
    clients: &HashMap<String, HashMap<String, String>>,
    slices: &HashMap<String, HashMap<String, String>>,
    dax_channel: u8,
    station: &str,
) -> Result<(String, HashMap<String, String>, String), String> {
    if slices.is_empty() {
        return Err("No active SmartSDR slice found on radio".to_owned());
    }

    let want_station = station.trim().to_ascii_lowercase();
    let mut matching_handles = HashSet::new();
    let mut handle_to_station = HashMap::new();
    for (norm_id, cprops) in clients {
        if let Some(cs) = cprops.get("station").map(|s| s.trim()).filter(|s| !s.is_empty()) {
            handle_to_station.insert(norm_id.clone(), cs.to_owned());
            if !want_station.is_empty() && cs.to_ascii_lowercase() == want_station {
                matching_handles.insert(norm_id.clone());
            }
        }
    }

    let dax_str = dax_channel.to_string();
    let (best_id, best_props) = slices
        .iter()
        .max_by_key(|(sid, props)| {
            let in_use = i32::from(props.get("in_use").map(String::as_str).unwrap_or("1") != "0");
            let c_handle = normalize_handle(props.get("client_handle").map(String::as_str).unwrap_or(""));
            let station_match =
                i32::from(!want_station.is_empty() && matching_handles.contains(&c_handle));
            let dax_match = i32::from(
                dax_channel > 0 && props.get("dax").map(String::as_str) == Some(dax_str.as_str()),
            );
            let active_match =
                i32::from(props.get("active").map(String::as_str).unwrap_or("0") == "1");
            let numeric_id = sid.parse::<i32>().unwrap_or(999);
            (in_use, station_match, dax_match, active_match, -numeric_id)
        })
        .ok_or_else(|| "No active SmartSDR slice found on radio".to_owned())?;

    let best_handle = normalize_handle(
        best_props
            .get("client_handle")
            .map(String::as_str)
            .unwrap_or(""),
    );
    let resolved_station = handle_to_station
        .get(&best_handle)
        .cloned()
        .unwrap_or_else(|| station.trim().to_owned());
    Ok((best_id.clone(), best_props.clone(), resolved_station))
}

fn extract_state(
    session: &SmartSdrSession,
    host: &str,
    port: u16,
    dax_channel: u8,
    slice_id: &str,
    resolved_station: &str,
    rfgain_info_msg: &str,
) -> FlexSliceControlState {
    let empty = HashMap::new();
    let props = session.slices.get(slice_id).unwrap_or(&empty);
    let pan_raw = props.get("pan").map(|s| s.trim()).unwrap_or("").to_owned();
    let pan_props = if !pan_raw.is_empty() {
        session.pans.get(&normalize_handle(&pan_raw)).unwrap_or(&empty)
    } else {
        &empty
    };

    let freq_mhz = props
        .get("RF_frequency")
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| (v * 1_000_000.0).round() / 1_000_000.0);

    let mode = props
        .get("mode")
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_default();
    let rxant = props
        .get("rxant")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| pan_props.get("rxant"))
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_default();
    let ant_list = parse_ant_list(
        props
            .get("ant_list")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| pan_props.get("ant_list"))
            .map(String::as_str)
            .unwrap_or(""),
    );
    let rfgain = parse_rfgain_int(props.get("rfgain").map(String::as_str))
        .or_else(|| parse_rfgain_int(pan_props.get("rfgain").map(String::as_str)));
    let (rfgain_info, _) = parse_rfgain_info(rfgain_info_msg, rfgain);
    let parsed_dax = props
        .get("dax")
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(dax_channel);

    FlexSliceControlState {
        host: host.to_owned(),
        port,
        slice_id: slice_id.to_owned(),
        slice_letter: slice_letter(slice_id, props),
        pan_id: pan_raw,
        station: resolved_station.to_owned(),
        dax_channel: parsed_dax,
        freq_mhz,
        mode,
        rxant,
        ant_list,
        rfgain,
        rfgain_info,
    }
}

/// Query current FlexRadio slice frequency, mode, RX antenna, antenna list, and RF gain metadata.
pub fn query_flex_slice_state(
    host: &str,
    port: u16,
    dax_channel: u8,
    station: &str,
    timeout: Duration,
) -> Result<FlexSliceControlState, String> {
    let target_host = host.trim();
    if target_host.is_empty() {
        return Err("FlexRadio host IP is not configured".to_owned());
    }
    let mut session = SmartSdrSession::connect(target_host, port, timeout)?;
    session.wait_handshake()?;
    let (code, msg) = session.command("sub client all", Duration::ZERO)?;
    if code != 0 {
        return Err(format!("SmartSDR sub client failed (0x{code:x}): {msg}"));
    }
    let (code, msg) = session.command("sub slice all", Duration::ZERO)?;
    if code != 0 {
        return Err(format!("SmartSDR sub slice failed (0x{code:x}): {msg}"));
    }
    let (code, _) = session.command("sub pan all", Duration::from_millis(150))?;
    if code != 0 {
        session.drain_status(Duration::from_millis(150));
    }

    let (slice_id, props, resolved_station) =
        select_target_slice(&session.clients, &session.slices, dax_channel, station)?;
    let pan_raw = props.get("pan").map(|s| s.trim()).unwrap_or("").to_owned();
    let mut rfgain_info_msg = String::new();
    if !pan_raw.is_empty() {
        if let Ok((0, info_msg)) =
            session.command(&format!("display pan rfgain_info {pan_raw}"), Duration::ZERO)
        {
            rfgain_info_msg = info_msg;
        }
    }

    Ok(extract_state(
        &session,
        target_host,
        port,
        dax_channel.max(1),
        &slice_id,
        &resolved_station,
        &rfgain_info_msg,
    ))
}

/// Apply frequency, mode, RX antenna, and/or RF gain changes to the targeted FlexRadio slice.
pub fn control_flex_slice(
    req: &FlexSliceControlRequest,
    timeout: Duration,
) -> Result<FlexSliceControlState, String> {
    let target_host = req.host.trim();
    if target_host.is_empty() {
        return Err("FlexRadio host IP is not configured".to_owned());
    }
    if req.freq_mhz.is_none()
        && req.mode.is_none()
        && req.rxant.is_none()
        && req.rfgain.is_none()
    {
        return Err("At least one of freq_mhz, mode, rxant, or rfgain must be provided".to_owned());
    }

    let clean_freq = req.freq_mhz.map(normalize_freq_mhz).transpose()?;
    let clean_mode = req.mode.as_deref().map(normalize_radio_mode).transpose()?;
    let clean_rxant = req.rxant.as_deref().map(normalize_antenna).transpose()?;
    let clean_rfgain = req.rfgain.map(normalize_rfgain).transpose()?;

    let mut session = SmartSdrSession::connect(target_host, req.port, timeout)?;
    session.wait_handshake()?;
    let (code, msg) = session.command("sub client all", Duration::ZERO)?;
    if code != 0 {
        return Err(format!("SmartSDR sub client failed (0x{code:x}): {msg}"));
    }
    let (code, msg) = session.command("sub slice all", Duration::ZERO)?;
    if code != 0 {
        return Err(format!("SmartSDR sub slice failed (0x{code:x}): {msg}"));
    }
    let (code, _) = session.command("sub pan all", Duration::from_millis(150))?;
    if code != 0 {
        session.drain_status(Duration::from_millis(150));
    }

    let (slice_id, props, resolved_station) =
        select_target_slice(&session.clients, &session.slices, req.dax_channel, &req.station)?;

    let pan_raw = props.get("pan").map(|s| s.trim()).unwrap_or("").to_owned();
    let empty = HashMap::new();
    let pan_props = if !pan_raw.is_empty() {
        session
            .pans
            .get(&normalize_handle(&pan_raw))
            .unwrap_or(&empty)
    } else {
        &empty
    };
    let live_ant_list = parse_ant_list(
        props
            .get("ant_list")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| pan_props.get("ant_list"))
            .map(String::as_str)
            .unwrap_or(""),
    );

    let mut rfgain_info_msg = String::new();
    if !pan_raw.is_empty() {
        if let Ok((0, info_msg)) =
            session.command(&format!("display pan rfgain_info {pan_raw}"), Duration::ZERO)
        {
            rfgain_info_msg = info_msg;
        }
    }
    let (rfgain_info, rfgain_from_radio) = parse_rfgain_info(&rfgain_info_msg, None);

    if let Some(ref ant) = clean_rxant {
        if !live_ant_list.is_empty() && !live_ant_list.contains(ant) {
            return Err(format!(
                "Unsupported RX antenna: {ant}. Available: {}",
                live_ant_list.join(", ")
            ));
        }
    }
    if let Some(gain) = clean_rfgain {
        if rfgain_from_radio && !rfgain_info.values.is_empty() && !rfgain_info.values.contains(&gain)
        {
            let allowed = rfgain_info
                .values
                .iter()
                .map(i32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "Unsupported RF gain: {gain} dB. Allowed: {allowed}"
            ));
        }
    }

    let pre_state = extract_state(
        &session,
        target_host,
        req.port,
        req.dax_channel.max(1),
        &slice_id,
        &resolved_station,
        &rfgain_info_msg,
    );

    if let Some(client_handle) = props
        .get("client_handle")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let c_props = session.clients.get(&normalize_handle(client_handle));
        let bind_id = c_props
            .and_then(|m| m.get("client_id"))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if client_handle.starts_with("0x") || client_handle.starts_with("0X") {
                    client_handle.to_owned()
                } else {
                    format!("0x{client_handle}")
                }
            });
        // MultiFLEX requires client bind for non-GUI sessions on some firmware; ignore unsupported.
        let _ = session.command(&format!("client bind client_id={bind_id}"), Duration::ZERO);
    }

    if let Some(freq) = clean_freq {
        let (code, msg) = session.command(&format!("slice tune {slice_id} {freq:.6}"), Duration::ZERO)?;
        if code != 0 {
            return Err(format!(
                "SmartSDR slice tune {slice_id} -> {freq:.6} failed (0x{code:x}): {msg}"
            ));
        }
    }

    if let Some(ref mode) = clean_mode {
        let (code, msg) = session.command(&format!("slice set {slice_id} mode={mode}"), Duration::ZERO)?;
        if code != 0 {
            return Err(format!(
                "SmartSDR slice mode {slice_id} -> {mode} failed (0x{code:x}): {msg}"
            ));
        }
    }

    if let Some(ref rxant) = clean_rxant {
        let (code, msg) =
            session.command(&format!("slice set {slice_id} rxant={rxant}"), Duration::ZERO)?;
        if code != 0 {
            return Err(format!(
                "SmartSDR slice rxant {slice_id} -> {rxant} failed (0x{code:x}): {msg}"
            ));
        }
    }

    if let Some(gain) = clean_rfgain {
        let mut gain_ok = false;
        let mut last_err = String::new();
        if !pan_raw.is_empty() {
            let (code, msg) = session.command(
                &format!("display pan set {pan_raw} rfgain={gain}"),
                Duration::ZERO,
            )?;
            if code == 0 {
                gain_ok = true;
            } else {
                last_err = format!(
                    "display pan set {pan_raw} rfgain={gain} failed (0x{code:x}): {msg}"
                );
            }
        }
        if !gain_ok {
            let (code, msg) =
                session.command(&format!("slice set {slice_id} rfgain={gain}"), Duration::ZERO)?;
            if code != 0 {
                let detail = format!("slice set {slice_id} rfgain={gain} failed (0x{code:x}): {msg}");
                if last_err.is_empty() {
                    return Err(format!("SmartSDR {detail}"));
                }
                return Err(format!("SmartSDR {last_err}; {detail}"));
            }
        }
    }

    session.drain_status(Duration::from_millis(200));

    if !pan_raw.is_empty() && (clean_freq.is_some() || clean_rxant.is_some()) {
        if let Ok((0, info_msg)) =
            session.command(&format!("display pan rfgain_info {pan_raw}"), Duration::ZERO)
        {
            rfgain_info_msg = info_msg;
        }
    }

    let mut state = extract_state(
        &session,
        target_host,
        req.port,
        req.dax_channel.max(1),
        &slice_id,
        &resolved_station,
        &rfgain_info_msg,
    );
    if let Some(freq) = clean_freq {
        if state.freq_mhz.is_none() || state.freq_mhz == pre_state.freq_mhz {
            state.freq_mhz = Some(freq);
        }
    }
    if let Some(mode) = clean_mode {
        if state.mode.is_empty() || state.mode == pre_state.mode {
            state.mode = mode;
        }
    }
    if let Some(rxant) = clean_rxant {
        if state.rxant.is_empty() || state.rxant == pre_state.rxant {
            state.rxant = rxant;
        }
    }
    if let Some(gain) = clean_rfgain {
        if state.rfgain.is_none() || state.rfgain == pre_state.rfgain {
            state.rfgain = Some(gain);
        }
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn spawn_mock_smartsdr(fail_pan_rfgain: bool) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);

        thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let _ = writeln!(writer, "V1.4.0.0");
            let _ = writeln!(writer, "H12345678");
            let _ = writer.flush();

            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                let trimmed = line.trim().to_owned();
                line.clear();
                let Some((seq_part, cmd)) = trimmed.split_once('|') else {
                    continue;
                };
                let seq = seq_part.trim_start_matches('C');
                seen_bg.lock().unwrap().push(cmd.to_owned());

                if cmd == "sub client all" {
                    let _ = writeln!(
                        writer,
                        "S0|client 0x5709ED63 connected client_id=9DDCE4EE-090F-4045-BEAF-4C4A456E4075 program=SmartSDR-Win station=BY5HB-M2"
                    );
                    let _ = writeln!(writer, "R{seq}|0|");
                } else if cmd == "sub slice all" {
                    let _ = writeln!(
                        writer,
                        "S0|slice 0 in_use=1 RF_frequency=14.074000 client_handle=0x5709ED63 index_letter=A rxant=RX_A mode=DIGU pan=0x40000000 dax=1 ant_list=ANT1,ANT2,RX_A,XVTA rfgain=24"
                    );
                    let _ = writeln!(writer, "R{seq}|0|");
                } else if cmd == "sub pan all" {
                    let _ = writeln!(
                        writer,
                        "S0|display pan 0x40000000 rfgain=24 rxant=RX_A ant_list=ANT1,ANT2,RX_A,XVTA"
                    );
                    let _ = writeln!(writer, "R{seq}|0|");
                } else if cmd.starts_with("display pan rfgain_info ") {
                    let _ = writeln!(writer, "R{seq}|0|-8,32,8,0,16,32");
                } else if cmd.starts_with("display pan set ") && fail_pan_rfgain {
                    let _ = writeln!(writer, "R{seq}|50000001|unsupported");
                } else if cmd.starts_with("slice tune 0 ") {
                    let freq = cmd.split_whitespace().last().unwrap_or("21.074000");
                    let _ = writeln!(writer, "S0|slice 0 RF_frequency={freq}");
                    let _ = writeln!(writer, "R{seq}|0|");
                } else if cmd.starts_with("slice set 0 ") {
                    let kv = cmd.strip_prefix("slice set 0 ").unwrap_or("");
                    let _ = writeln!(writer, "S0|slice 0 {kv}");
                    let _ = writeln!(writer, "R{seq}|0|");
                } else {
                    let _ = writeln!(writer, "R{seq}|0|");
                }
                let _ = writer.flush();
            }
        });

        (port, seen)
    }

    #[test]
    fn query_and_control_send_canonical_smartsdr_verbs() {
        let (q_port, _) = spawn_mock_smartsdr(false);
        let state = query_flex_slice_state("127.0.0.1", q_port, 1, "BY5HB-M2", Duration::from_secs(3))
            .unwrap();
        assert_eq!(state.slice_id, "0");
        assert_eq!(state.slice_letter, "A");
        assert_eq!(state.freq_mhz, Some(14.074));
        assert_eq!(state.mode, "DIGU");
        assert_eq!(state.rxant, "RX_A");
        assert_eq!(state.ant_list, vec!["ANT1", "ANT2", "RX_A", "XVTA"]);
        assert_eq!(state.rfgain, Some(24));
        assert_eq!(state.rfgain_info.values, vec![-8, 0, 8, 16, 24, 32]);

        let (c_port, cmds) = spawn_mock_smartsdr(false);
        let updated = control_flex_slice(
            &FlexSliceControlRequest {
                host: "127.0.0.1".to_owned(),
                port: c_port,
                dax_channel: 1,
                station: "BY5HB-M2".to_owned(),
                freq_mhz: Some(21.074),
                mode: Some("USB".to_owned()),
                rxant: Some("ANT1".to_owned()),
                rfgain: Some(16),
            },
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(updated.freq_mhz, Some(21.074));
        assert_eq!(updated.mode, "USB");
        assert_eq!(updated.rxant, "ANT1");
        assert_eq!(updated.rfgain, Some(16));

        let sent = cmds.lock().unwrap();
        assert!(sent.iter().any(|c| c == "client bind client_id=9DDCE4EE-090F-4045-BEAF-4C4A456E4075"));
        assert!(sent.iter().any(|c| c == "slice tune 0 21.074000"));
        assert!(sent.iter().any(|c| c == "slice set 0 mode=USB"));
        assert!(sent.iter().any(|c| c == "slice set 0 rxant=ANT1"));
        assert!(sent.iter().any(|c| c == "display pan set 0x40000000 rfgain=16"));
    }

    #[test]
    fn rfgain_falls_back_to_slice_set_when_pan_set_fails() {
        let (port, cmds) = spawn_mock_smartsdr(true);
        let updated = control_flex_slice(
            &FlexSliceControlRequest {
                host: "127.0.0.1".to_owned(),
                port,
                dax_channel: 1,
                station: "BY5HB-M2".to_owned(),
                freq_mhz: None,
                mode: None,
                rxant: None,
                rfgain: Some(8),
            },
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(updated.rfgain, Some(8));
        let sent = cmds.lock().unwrap();
        assert!(sent.iter().any(|c| c == "display pan set 0x40000000 rfgain=8"));
        assert!(sent.iter().any(|c| c == "slice set 0 rfgain=8"));
    }
}
