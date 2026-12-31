//! Read-only FlexRadio SmartSDR VITA-49 S-Meter monitor (passive TCP + UDP).
//!
//! Never sends `client bind` or any mutating radio command; only queries
//! `meter list`, binds an ephemeral local UDP port via `client udpport`,
//! subscribes with `sub meter <id>`, and unsubscribes cleanly on stop.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FLEX_OUI_CLASS_METER: u16 = 0x8002;
const SMETER_S9_DBM: f32 = -73.0;
const SMETER_S0_DBM: f32 = -127.0;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const EMIT_INTERVAL: Duration = Duration::from_millis(180);
const PEAK_WINDOW: Duration = Duration::from_secs(2);
const STALE_TIMEOUT: Duration = Duration::from_secs(4);
const RECONNECT_DELAY: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq)]
pub struct FlexMeterSnapshot {
    pub active: bool,
    pub dbm: Option<f32>,
    pub s_text: String,
    pub pct: f32,
    pub peak_dbm: Option<f32>,
    pub peak_s_text: String,
    pub peak_pct: f32,
    pub meter_id: Option<u16>,
    pub meter_name: String,
    pub slice_id: String,
}

impl Default for FlexMeterSnapshot {
    fn default() -> Self {
        Self {
            active: false,
            dbm: None,
            s_text: "--".to_owned(),
            pct: 0.0,
            peak_dbm: None,
            peak_s_text: "--".to_owned(),
            peak_pct: 0.0,
            meter_id: None,
            meter_name: String::new(),
            slice_id: String::new(),
        }
    }
}

/// Convert dBm to standard HF S-meter reading (S9 = -73 dBm, 6 dB/S-unit).
/// Returns `(rounded_dbm, s_text, bar_pct_0_to_100)` with S9 at 60%.
pub fn dbm_to_s_meter(dbm: f32) -> (f32, String, f32) {
    let val = if dbm.is_finite() { dbm } else { SMETER_S0_DBM };
    let (s_text, pct) = if val >= SMETER_S9_DBM {
        let over = (val - SMETER_S9_DBM).round() as i32;
        let text = if over <= 0 {
            "S9".to_owned()
        } else {
            format!("S9+{over}")
        };
        let p = 60.0 + (((val - SMETER_S9_DBM) / 60.0) * 40.0).clamp(0.0, 40.0);
        (text, p)
    } else {
        let s_float = (9.0 + (val - SMETER_S9_DBM) / 6.0).max(0.0);
        let s_int = (s_float.round() as i32).clamp(0, 9);
        let p = (((val - SMETER_S0_DBM) / (SMETER_S9_DBM - SMETER_S0_DBM)) * 60.0).clamp(0.0, 60.0);
        (format!("S{s_int}"), p)
    };
    let rounded_dbm = (val * 10.0).round() / 10.0;
    let rounded_pct = (pct * 10.0).round() / 10.0;
    (rounded_dbm, s_text, rounded_pct)
}

/// Parse SmartSDR `meter list` `#`-delimited `id.field=val` response.
pub fn parse_meter_list(reply_body: &str) -> BTreeMap<u16, HashMap<String, String>> {
    let mut meters: BTreeMap<u16, HashMap<String, String>> = BTreeMap::new();
    for token in reply_body.split('#') {
        let Some((left, val)) = token.split_once('=') else {
            continue;
        };
        let Some((mid_s, field)) = left.split_once('.') else {
            continue;
        };
        let Ok(mid) = mid_s.trim().parse::<u16>() else {
            continue;
        };
        meters
            .entry(mid)
            .or_default()
            .insert(field.trim().to_owned(), val.trim().to_owned());
    }
    meters
}

/// Pick the slice passband S-meter (`src=SLC`, `num=<slice_id>`, `nam=LEVEL`).
pub fn select_slice_s_meter(
    meters: &BTreeMap<u16, HashMap<String, String>>,
    slice_id: &str,
) -> Option<(u16, String, String)> {
    let want_num = if slice_id.trim().is_empty() {
        "0"
    } else {
        slice_id.trim()
    };
    let mut best: Option<((u8, u8, i32), u16, String, String)> = None;
    for (&mid, info) in meters {
        if !info
            .get("src")
            .is_some_and(|s| s.eq_ignore_ascii_case("SLC"))
        {
            continue;
        }
        let unit = info
            .get("unit")
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if !unit.is_empty() && unit != "dbm" && unit != "dbfs" {
            continue;
        }
        let num = info.get("num").map(|s| s.trim()).unwrap_or("");
        let nam = info
            .get("nam")
            .map(|s| s.trim().to_ascii_uppercase())
            .unwrap_or_default();
        let nam_rank = match nam.as_str() {
            "LEVEL" => 4,
            "AGC+" => 3,
            "24KHZ" => 2,
            "ESC" => 1,
            _ => 0,
        };
        if nam_rank == 0 {
            continue;
        }
        let num_match = u8::from(num == want_num);
        let key = (num_match, nam_rank, -i32::from(mid));
        if best.as_ref().is_none_or(|(bkey, ..)| key > *bkey) {
            best = Some((key, mid, nam, num.to_owned()));
        }
    }
    best.map(|(_, mid, nam, num)| (mid, nam, num))
}

/// Decode FlexRadio SmartSDR VITA-49 meter packet into `(meter_id, value_dbm)` pairs.
pub fn parse_vita49_meter_packet(data: &[u8]) -> Vec<(u16, f32)> {
    if data.len() < 16 {
        return Vec::new();
    }
    let hdr = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let pkt_type = (hdr >> 28) & 0x0F;
    let has_class = ((hdr >> 27) & 0x01) != 0;
    let has_trailer = ((hdr >> 26) & 0x01) != 0;
    let tsi = (hdr >> 22) & 0x03;
    let tsf = (hdr >> 20) & 0x03;
    let words = (hdr & 0xFFFF) as usize;

    if pkt_type != 1 && pkt_type != 3 {
        return Vec::new();
    }
    let pkt_bytes = words * 4;
    if pkt_bytes < 16 || pkt_bytes > data.len() {
        return Vec::new();
    }

    let mut off = 8usize; // header + stream_id
    if has_class {
        if off + 8 > pkt_bytes {
            return Vec::new();
        }
        let packet_class = u16::from_be_bytes([data[off + 6], data[off + 7]]);
        off += 8;
        if packet_class != FLEX_OUI_CLASS_METER {
            return Vec::new();
        }
    }
    if tsi != 0 {
        off += 4;
    }
    if tsf != 0 {
        off += 8;
    }

    let payload_end = pkt_bytes.saturating_sub(if has_trailer { 4 } else { 0 });
    if off >= payload_end {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut pos = off;
    while pos + 4 <= payload_end {
        let meter_id = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let raw_val = i16::from_be_bytes([data[pos + 2], data[pos + 3]]);
        out.push((meter_id, f32::from(raw_val) / 128.0));
        pos += 4;
    }
    out
}

struct Shared {
    target: (String, u16, String),
    generation: u64,
    stop: bool,
    worker_started: bool,
    meter_id: Option<u16>,
    meter_name: String,
    slice_id: String,
    dbm: Option<f32>,
    peak_dbm: Option<f32>,
    last_rx: Option<Instant>,
    history: VecDeque<(Instant, f32)>,
}

impl Shared {
    fn new() -> Self {
        Self {
            target: (String::new(), 4992, "0".to_owned()),
            generation: 0,
            stop: false,
            worker_started: false,
            meter_id: None,
            meter_name: String::new(),
            slice_id: String::new(),
            dbm: None,
            peak_dbm: None,
            last_rx: None,
            history: VecDeque::with_capacity(64),
        }
    }

    fn clear_reading(&mut self) {
        self.meter_id = None;
        self.meter_name.clear();
        self.slice_id.clear();
        self.dbm = None;
        self.peak_dbm = None;
        self.last_rx = None;
        self.history.clear();
    }

    fn record_sample(&mut self, dbm: f32) {
        let now = Instant::now();
        self.dbm = Some(dbm);
        self.last_rx = Some(now);
        if self.history.len() >= 64 {
            self.history.pop_front();
        }
        self.history.push_back((now, dbm));
        while let Some(&(ts, _)) = self.history.front() {
            if now.saturating_duration_since(ts) > PEAK_WINDOW {
                self.history.pop_front();
            } else {
                break;
            }
        }
        self.peak_dbm = self
            .history
            .iter()
            .map(|&(_, v)| v)
            .fold(None, |acc: Option<f32>, v| Some(acc.map_or(v, |a| a.max(v))));
    }
}

/// Passive background FlexRadio VITA-49 S-meter monitor.
pub struct FlexMeterMonitor {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl FlexMeterMonitor {
    pub fn new(on_wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            shared: Arc::new((Mutex::new(Shared::new()), Condvar::new())),
            on_wake,
            worker: Mutex::new(None),
        }
    }

    fn ensure_worker(&self) {
        let (lock, _) = &*self.shared;
        let mut guard = lock.lock().unwrap();
        if guard.worker_started || guard.stop {
            return;
        }
        guard.worker_started = true;
        drop(guard);

        let shared = Arc::clone(&self.shared);
        let on_wake = self.on_wake.clone();
        if let Ok(handle) = thread::Builder::new()
            .name("flex-smeter".into())
            .spawn(move || run_meter_loop(shared, on_wake))
        {
            *self.worker.lock().unwrap() = Some(handle);
        }
    }

    pub fn configure(&self, host: &str, port: u16, slice_id: &str) {
        let norm_host = host.trim().to_owned();
        let norm_port = if port == 0 { 4992 } else { port };
        let norm_slice = if slice_id.trim().is_empty() {
            "0".to_owned()
        } else {
            slice_id.trim().to_owned()
        };
        let norm = (norm_host.clone(), norm_port, norm_slice);

        let mut changed = false;
        {
            let (lock, cv) = &*self.shared;
            let mut guard = lock.lock().unwrap();
            if norm != guard.target {
                guard.target = norm;
                guard.generation += 1;
                changed = true;
                if norm_host.is_empty() {
                    guard.clear_reading();
                }
                cv.notify_all();
            }
        }
        if !norm_host.is_empty() {
            self.ensure_worker();
        }
        if changed && norm_host.is_empty() {
            if let Some(cb) = &self.on_wake {
                cb();
            }
        }
    }

    pub fn clear(&self) {
        self.configure("", 4992, "0");
    }

    pub fn snapshot(&self) -> FlexMeterSnapshot {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().unwrap();
        let stale = guard.dbm.is_none()
            || guard
                .last_rx
                .is_none_or(|ts| ts.elapsed() > STALE_TIMEOUT);
        if stale {
            return FlexMeterSnapshot {
                active: false,
                dbm: None,
                s_text: "--".to_owned(),
                pct: 0.0,
                peak_dbm: None,
                peak_s_text: "--".to_owned(),
                peak_pct: 0.0,
                meter_id: guard.meter_id,
                meter_name: guard.meter_name.clone(),
                slice_id: guard.slice_id.clone(),
            };
        }
        let dbm = guard.dbm.unwrap();
        let (cur_dbm, cur_s, cur_pct) = dbm_to_s_meter(dbm);
        let pk_val = guard.peak_dbm.unwrap_or(dbm);
        let (pk_dbm, pk_s, pk_pct) = dbm_to_s_meter(pk_val);
        FlexMeterSnapshot {
            active: true,
            dbm: Some(cur_dbm),
            s_text: cur_s,
            pct: cur_pct,
            peak_dbm: Some(pk_dbm),
            peak_s_text: pk_s,
            peak_pct: pk_pct,
            meter_id: guard.meter_id,
            meter_name: guard.meter_name.clone(),
            slice_id: guard.slice_id.clone(),
        }
    }

    pub fn shutdown(&self) {
        {
            let (lock, cv) = &*self.shared;
            let mut guard = lock.lock().unwrap();
            guard.stop = true;
            guard.generation += 1;
            cv.notify_all();
        }
        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FlexMeterMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn target_changed(shared: &Arc<(Mutex<Shared>, Condvar)>, gen: u64) -> bool {
    let (lock, _) = &**shared;
    let guard = lock.lock().unwrap();
    guard.stop || guard.generation != gen
}

fn run_meter_loop(
    shared: Arc<(Mutex<Shared>, Condvar)>,
    on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let (lock, cv) = &*shared;
    loop {
        let (host, port, slice_id, gen) = {
            let guard = lock.lock().unwrap();
            if guard.stop {
                return;
            }
            if guard.target.0.is_empty() {
                let _ = cv.wait_timeout(guard, Duration::from_secs(1)).unwrap();
                continue;
            }
            (
                guard.target.0.clone(),
                guard.target.1,
                guard.target.2.clone(),
                guard.generation,
            )
        };

        let _ = stream_session(&shared, &on_wake, &host, port, &slice_id, gen);

        let same_target = {
            let mut guard = lock.lock().unwrap();
            if guard.stop {
                return;
            }
            let same = guard.generation == gen;
            if same {
                guard.clear_reading();
            }
            same
        };
        if same_target {
            if let Some(cb) = &on_wake {
                cb();
            }
            let guard = lock.lock().unwrap();
            if !guard.stop && guard.generation == gen {
                let _ = cv.wait_timeout(guard, RECONNECT_DELAY).unwrap();
            }
        }
    }
}

fn read_tcp_line(
    sock: &mut TcpStream,
    buf: &mut String,
    deadline: Instant,
    shared: &Arc<(Mutex<Shared>, Condvar)>,
    gen: u64,
) -> Result<String, ()> {
    let mut chunk = [0u8; 4096];
    while !buf.contains('\n') {
        let now = Instant::now();
        if now >= deadline || target_changed(shared, gen) {
            return Err(());
        }
        let step = (deadline - now).min(Duration::from_millis(300));
        let _ = sock.set_read_timeout(Some(step));
        match sock.read(&mut chunk) {
            Ok(0) => return Err(()),
            Ok(n) => buf.push_str(&String::from_utf8_lossy(&chunk[..n])),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock
                        | ErrorKind::TimedOut
                        | ErrorKind::Interrupted
                        | ErrorKind::ConnectionReset
                ) => {}
            Err(_) => return Err(()),
        }
    }
    let pos = buf.find('\n').unwrap();
    let line = buf[..pos].trim_end_matches('\r').to_owned();
    buf.drain(..=pos);
    Ok(line)
}

fn send_cmd(
    sock: &mut TcpStream,
    buf: &mut String,
    seq: &mut u32,
    cmd: &str,
    shared: &Arc<(Mutex<Shared>, Condvar)>,
    gen: u64,
) -> Result<(u32, String), ()> {
    *seq += 1;
    let my_seq = *seq;
    let line = format!("C{my_seq}|{cmd}\n");
    sock.write_all(line.as_bytes()).map_err(|_| ())?;
    sock.flush().map_err(|_| ())?;

    let deadline = Instant::now() + Duration::from_secs(4);
    let prefix = format!("R{my_seq}|");
    loop {
        let resp = read_tcp_line(sock, buf, deadline, shared, gen)?;
        if let Some(rest) = resp.strip_prefix(&prefix) {
            let mut parts = rest.splitn(2, '|');
            let code_s = parts.next().unwrap_or("1").trim();
            let msg = parts.next().unwrap_or("").trim().to_owned();
            let code = u32::from_str_radix(code_s, 16).unwrap_or(1);
            return Ok((code, msg));
        }
    }
}

fn stream_session(
    shared: &Arc<(Mutex<Shared>, Condvar)>,
    on_wake: &Option<Arc<dyn Fn() + Send + Sync>>,
    host: &str,
    port: u16,
    slice_id: &str,
    gen: u64,
) -> Result<(), ()> {
    let udp = UdpSocket::bind("0.0.0.0:0").map_err(|_| ())?;
    let _ = udp.set_read_timeout(Some(Duration::from_millis(120)));
    let udp_port = udp.local_addr().map_err(|_| ())?.port();

    let addr = (host, port)
        .to_socket_addrs()
        .map_err(|_| ())?
        .next()
        .ok_or(())?;
    let mut tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|_| ())?;
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(2)));

    let mut buf = String::new();
    let mut seq = 0u32;

    // Wait for SmartSDR handle `H...`.
    let hs_deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let line = read_tcp_line(&mut tcp, &mut buf, hs_deadline, shared, gen)?;
        if line.starts_with('H') && line.len() > 1 {
            break;
        }
    }

    let (code, msg) = send_cmd(&mut tcp, &mut buf, &mut seq, "meter list", shared, gen)?;
    if code != 0 {
        return Err(());
    }
    let meters = parse_meter_list(&msg);
    let Some((meter_id, meter_name, actual_slice)) = select_slice_s_meter(&meters, slice_id) else {
        return Err(());
    };

    let (code, _) = send_cmd(
        &mut tcp,
        &mut buf,
        &mut seq,
        &format!("client udpport {udp_port}"),
        shared,
        gen,
    )?;
    if code != 0 {
        return Err(());
    }
    let (code, _) = send_cmd(
        &mut tcp,
        &mut buf,
        &mut seq,
        &format!("sub meter {meter_id}"),
        shared,
        gen,
    )?;
    if code != 0 {
        return Err(());
    }

    {
        let (lock, _) = &**shared;
        let mut guard = lock.lock().unwrap();
        guard.meter_id = Some(meter_id);
        guard.meter_name = meter_name;
        guard.slice_id = actual_slice;
    }

    let _ = tcp.set_nonblocking(true);
    let mut last_ping = Instant::now();
    let mut last_emit = Instant::now() - EMIT_INTERVAL;
    let mut udp_buf = [0u8; 4096];
    let mut tcp_buf = [0u8; 4096];
    let removed_needle = format!("meter {meter_id} removed");

    while !target_changed(shared, gen) {
        match udp.recv(&mut udp_buf) {
            Ok(n) => {
                let pairs = parse_vita49_meter_packet(&udp_buf[..n]);
                for (m_id, val_dbm) in pairs {
                    if m_id == meter_id {
                        {
                            let (lock, _) = &**shared;
                            lock.lock().unwrap().record_sample(val_dbm);
                        }
                        if last_emit.elapsed() >= EMIT_INTERVAL {
                            last_emit = Instant::now();
                            if let Some(cb) = on_wake {
                                cb();
                            }
                        }
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock
                        | ErrorKind::TimedOut
                        | ErrorKind::Interrupted
                        | ErrorKind::ConnectionReset
                ) => {}
            Err(_) => break,
        }

        // Non-blocking TCP drain to detect disconnect or meter removal.
        match tcp.read(&mut tcp_buf) {
            Ok(0) => break,
            Ok(n) => {
                let text = String::from_utf8_lossy(&tcp_buf[..n]);
                if text.contains(&removed_needle) {
                    break;
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }

        if last_ping.elapsed() >= KEEPALIVE_INTERVAL {
            seq += 1;
            let _ = tcp.set_nonblocking(false);
            let _ = tcp.set_write_timeout(Some(Duration::from_secs(2)));
            if writeln!(tcp, "C{seq}|ping").and_then(|()| tcp.flush()).is_err() {
                break;
            }
            let _ = tcp.set_nonblocking(true);
            last_ping = Instant::now();
        }
    }

    // Clean unsubscribe before closing.
    let _ = tcp.set_nonblocking(false);
    let _ = tcp.set_write_timeout(Some(Duration::from_millis(400)));
    seq += 1;
    let _ = writeln!(tcp, "C{seq}|unsub meter {meter_id}");
    let _ = tcp.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::TcpListener;

    fn build_meter_vita49(pairs: &[(u16, i16)]) -> Vec<u8> {
        let words = 4 + pairs.len(); // hdr(1) + sid(1) + class(2) + payload(pairs)
        let hdr = (3u32 << 28) | (1u32 << 27) | (words as u32 & 0xFFFF);
        let mut out = Vec::with_capacity(words * 4);
        out.extend_from_slice(&hdr.to_be_bytes());
        out.extend_from_slice(&0x0000_0700u32.to_be_bytes());
        out.extend_from_slice(&0x0000_1C2D_534C_8002u64.to_be_bytes());
        for &(id, raw) in pairs {
            out.extend_from_slice(&id.to_be_bytes());
            out.extend_from_slice(&raw.to_be_bytes());
        }
        out
    }

    #[test]
    fn dbm_s_meter_mapping_matches_hf_calibration() {
        assert_eq!(dbm_to_s_meter(-127.0), (-127.0, "S0".to_owned(), 0.0));
        assert_eq!(dbm_to_s_meter(-73.0), (-73.0, "S9".to_owned(), 60.0));
        assert_eq!(dbm_to_s_meter(-53.0), (-53.0, "S9+20".to_owned(), 73.3));
        assert_eq!(dbm_to_s_meter(-13.0), (-13.0, "S9+60".to_owned(), 100.0));
    }

    #[test]
    fn meter_list_and_vita49_parser_work_together() {
        let reply = "12.src=SLC#12.num=0#12.nam=AGC+#12.unit=dBm#13.src=SLC#13.num=0#13.nam=LEVEL#13.unit=dBm#14.src=SLC#14.num=1#14.nam=LEVEL#14.unit=dBm";
        let meters = parse_meter_list(reply);
        assert_eq!(
            select_slice_s_meter(&meters, "0"),
            Some((13, "LEVEL".to_owned(), "0".to_owned()))
        );
        assert_eq!(
            select_slice_s_meter(&meters, "1"),
            Some((14, "LEVEL".to_owned(), "1".to_owned()))
        );

        let pkt = build_meter_vita49(&[(13, -9600), (14, -6400)]);
        assert_eq!(parse_vita49_meter_packet(&pkt), vec![(13, -75.0), (14, -50.0)]);
    }

    #[test]
    fn monitor_streams_smeter_passively_without_client_bind_and_unsubscribes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cmds = Arc::new(Mutex::new(Vec::new()));
        let cmds_bg = Arc::clone(&cmds);

        let server = thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = std::io::BufReader::new(stream);
            let _ = writeln!(writer, "H22223333");
            let _ = writer.flush();

            let mut udp_port: Option<u16> = None;
            let udp_tx = UdpSocket::bind("127.0.0.1:0").unwrap();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                let trimmed = line.trim().to_owned();
                line.clear();
                let Some((seq_part, cmd)) = trimmed.split_once('|') else {
                    continue;
                };
                let seq = seq_part.trim_start_matches('C');
                cmds_bg.lock().unwrap().push(cmd.to_owned());

                if cmd == "meter list" {
                    let _ = writeln!(
                        writer,
                        "R{seq}|0|13.src=SLC#13.num=0#13.nam=LEVEL#13.unit=dBm#13.fps=10"
                    );
                } else if let Some(p) = cmd.strip_prefix("client udpport ") {
                    udp_port = p.trim().parse().ok();
                    let _ = writeln!(writer, "R{seq}|0|");
                } else if cmd == "sub meter 13" {
                    let _ = writeln!(writer, "R{seq}|0|");
                    let _ = writer.flush();
                    if let Some(p) = udp_port {
                        let pkt1 = build_meter_vita49(&[(13, -9600)]); // -75.0 dBm
                        let pkt2 = build_meter_vita49(&[(13, -8960)]); // -70.0 dBm (peak)
                        let _ = udp_tx.send_to(&pkt1, ("127.0.0.1", p));
                        let _ = udp_tx.send_to(&pkt2, ("127.0.0.1", p));
                    }
                    continue;
                } else {
                    let _ = writeln!(writer, "R{seq}|0|");
                }
                let _ = writer.flush();
                if cmd.starts_with("unsub meter ") {
                    break;
                }
            }
        });

        let mon = FlexMeterMonitor::new(None);
        mon.configure("127.0.0.1", port, "0");

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut snap = FlexMeterSnapshot::default();
        while Instant::now() < deadline {
            snap = mon.snapshot();
            if snap.active && snap.peak_dbm == Some(-70.0) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(snap.active);
        assert_eq!(snap.peak_dbm, Some(-70.0));
        assert_eq!(snap.peak_s_text, "S9+3");

        mon.shutdown();
        let _ = server.join();

        let sent = cmds.lock().unwrap();
        assert!(!sent.iter().any(|c| c.contains("client bind")));
        assert!(sent.iter().any(|c| c == "sub meter 13"));
        assert!(sent.iter().any(|c| c == "unsub meter 13"));
    }
}
