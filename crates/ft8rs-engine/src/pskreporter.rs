//! Zero-dependency PSKReporter IPFIX (RFC 5101) UDP spot uploader.

use std::collections::HashMap;
use std::net::UdpSocket;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::dxcc::extract_ft8_spot;

pub const DEFAULT_PSKR_HOST: &str = "report.pskreporter.info";
pub const DEFAULT_PSKR_PORT: u16 = 4739;
pub const DEFAULT_PSKR_INTERVAL_SEC: u64 = 300;

const IPFIX_VERSION: u16 = 0x000A;
const TMPL_ID_RECV_BASIC: u16 = 0x9992;
const TMPL_ID_RECV_ANT: u16 = 0x9994;
const TMPL_ID_SEND_NOGRID: u16 = 0x9993;
const TMPL_ID_SEND_GRID: u16 = 0x9995;

// Receiver templates (Set ID 0x0003) from pskreporter.info/pskdev.html.
const RECV_TEMPLATE_BASIC: &[u8] = &[
    0x00, 0x03, 0x00, 0x24, 0x99, 0x92, 0x00, 0x03, 0x00, 0x01, 0x80, 0x02, 0xFF, 0xFF, 0x00,
    0x00, 0x76, 0x8F, 0x80, 0x04, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, 0x80, 0x08, 0xFF, 0xFF,
    0x00, 0x00, 0x76, 0x8F, 0x00, 0x00,
];

const RECV_TEMPLATE_ANT: &[u8] = &[
    0x00, 0x03, 0x00, 0x2C, 0x99, 0x94, 0x00, 0x04, 0x00, 0x01, 0x80, 0x02, 0xFF, 0xFF, 0x00,
    0x00, 0x76, 0x8F, 0x80, 0x04, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, 0x80, 0x08, 0xFF, 0xFF,
    0x00, 0x00, 0x76, 0x8F, 0x80, 0x09, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, 0x00, 0x00,
];

// Sender templates (Set ID 0x0002).
const SEND_TEMPLATE_NOGRID: &[u8] = &[
    0x00, 0x02, 0x00, 0x34, 0x99, 0x93, 0x00, 0x06, 0x80, 0x01, 0xFF, 0xFF, 0x00, 0x00, 0x76,
    0x8F, 0x80, 0x05, 0x00, 0x04, 0x00, 0x00, 0x76, 0x8F, 0x80, 0x06, 0x00, 0x01, 0x00, 0x00,
    0x76, 0x8F, 0x80, 0x0A, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, 0x80, 0x0B, 0x00, 0x01, 0x00,
    0x00, 0x76, 0x8F, 0x00, 0x96, 0x00, 0x04,
];

const SEND_TEMPLATE_GRID: &[u8] = &[
    0x00, 0x02, 0x00, 0x3C, 0x99, 0x95, 0x00, 0x07, 0x80, 0x01, 0xFF, 0xFF, 0x00, 0x00, 0x76,
    0x8F, 0x80, 0x05, 0x00, 0x04, 0x00, 0x00, 0x76, 0x8F, 0x80, 0x06, 0x00, 0x01, 0x00, 0x00,
    0x76, 0x8F, 0x80, 0x0A, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, 0x80, 0x0B, 0x00, 0x01, 0x00,
    0x00, 0x76, 0x8F, 0x80, 0x03, 0xFF, 0xFF, 0x00, 0x00, 0x76, 0x8F, 0x00, 0x96, 0x00, 0x04,
];

const MAX_BATCH_SPOTS: usize = 25;
const MAX_PACKET_BYTES: usize = 1200;
const DEDUP_WINDOW: Duration = Duration::from_secs(300);
const MANUAL_FLUSH_COOLDOWN: Duration = Duration::from_secs(15);
const TEMPLATE_RESEND_PACKETS: u64 = 3;
const TEMPLATE_RESEND_INTERVAL: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PskReporterConfig {
    pub enabled: bool,
    pub callsign: String,
    pub locator: String,
    pub antenna: String,
    pub host: String,
    pub port: u16,
    pub interval_sec: u64,
}

impl Default for PskReporterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            callsign: String::new(),
            locator: String::new(),
            antenna: String::new(),
            host: DEFAULT_PSKR_HOST.to_owned(),
            port: DEFAULT_PSKR_PORT,
            interval_sec: DEFAULT_PSKR_INTERVAL_SEC,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PskReporterStatus {
    pub enabled: bool,
    pub callsign: String,
    pub locator: String,
    pub host: String,
    pub port: u16,
    pub interval_sec: u64,
    pub pending_count: usize,
    pub uploaded_count: u64,
    pub packets_sent: u64,
    pub last_upload_utc: String,
    pub last_error: String,
    pub dial_freq_hz: u64,
    pub next_flush_in_sec: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PskSpot {
    pub sender_callsign: String,
    pub sender_locator: String,
    pub frequency_hz: u32,
    pub snr: i8,
    pub mode: String,
    pub flow_start_seconds: u32,
}

fn encode_str(out: &mut Vec<u8>, value: &str) {
    let raw = value.as_bytes();
    let len = raw.len().min(254);
    out.push(len as u8);
    out.extend_from_slice(&raw[..len]);
}

fn pad4(data: &mut Vec<u8>) {
    let rem = data.len() % 4;
    if rem != 0 {
        data.resize(data.len() + (4 - rem), 0);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn encode_ipfix_packet(
    receiver_call: &str,
    receiver_locator: &str,
    software: &str,
    antenna: &str,
    spots: &[PskSpot],
    seq_num: u32,
    session_id: u32,
    send_templates: bool,
    export_time: u32,
) -> Vec<u8> {
    let ant = antenna.trim();
    let use_ant = !ant.is_empty();
    let recv_tmpl_id = if use_ant {
        TMPL_ID_RECV_ANT
    } else {
        TMPL_ID_RECV_BASIC
    };

    let mut body = Vec::with_capacity(512);
    if send_templates {
        body.extend_from_slice(if use_ant {
            RECV_TEMPLATE_ANT
        } else {
            RECV_TEMPLATE_BASIC
        });
        let has_nogrid = spots.iter().any(|s| s.sender_locator.is_empty());
        let has_grid = spots.iter().any(|s| !s.sender_locator.is_empty());
        if has_nogrid {
            body.extend_from_slice(SEND_TEMPLATE_NOGRID);
        }
        if has_grid {
            body.extend_from_slice(SEND_TEMPLATE_GRID);
        }
    }

    // Receiver Data Set.
    let mut recv_payload = Vec::with_capacity(64);
    encode_str(&mut recv_payload, receiver_call);
    encode_str(&mut recv_payload, receiver_locator);
    encode_str(&mut recv_payload, software);
    if use_ant {
        encode_str(&mut recv_payload, ant);
    }
    pad4(&mut recv_payload);
    body.extend_from_slice(&recv_tmpl_id.to_be_bytes());
    body.extend_from_slice(&((4 + recv_payload.len()) as u16).to_be_bytes());
    body.extend_from_slice(&recv_payload);

    // Sender Data Sets (grouped by grid presence).
    for (tmpl_id, want_grid) in [(TMPL_ID_SEND_NOGRID, false), (TMPL_ID_SEND_GRID, true)] {
        let mut group_payload = Vec::new();
        for spot in spots
            .iter()
            .filter(|s| (!s.sender_locator.is_empty()) == want_grid)
        {
            encode_str(&mut group_payload, &spot.sender_callsign);
            group_payload.extend_from_slice(&spot.frequency_hz.to_be_bytes());
            group_payload.push(spot.snr as u8);
            encode_str(&mut group_payload, &spot.mode);
            group_payload.push(1); // informationSource: 1 = automatically extracted
            if want_grid {
                encode_str(&mut group_payload, &spot.sender_locator);
            }
            group_payload.extend_from_slice(&spot.flow_start_seconds.to_be_bytes());
        }
        if group_payload.is_empty() {
            continue;
        }
        pad4(&mut group_payload);
        body.extend_from_slice(&tmpl_id.to_be_bytes());
        body.extend_from_slice(&((4 + group_payload.len()) as u16).to_be_bytes());
        body.extend_from_slice(&group_payload);
    }

    let total_len = (16 + body.len()) as u16;
    let mut packet = Vec::with_capacity(total_len as usize);
    packet.extend_from_slice(&IPFIX_VERSION.to_be_bytes());
    packet.extend_from_slice(&total_len.to_be_bytes());
    packet.extend_from_slice(&export_time.to_be_bytes());
    packet.extend_from_slice(&seq_num.to_be_bytes());
    packet.extend_from_slice(&session_id.to_be_bytes());
    packet.extend_from_slice(&body);
    packet
}

struct Inner {
    software: String,
    cfg: PskReporterConfig,
    session_id: u32,
    seq_num: u32,
    packets_sent: u64,
    spots_uploaded: u64,
    last_upload_utc: String,
    last_upload_at: Option<Instant>,
    last_template_at: Option<Instant>,
    last_error: String,
    last_dial_freq_hz: u64,
    pending: Vec<PskSpot>,
    seen: HashMap<(String, u32), (Instant, bool)>,
    next_flush_at: Option<Instant>,
    rng_state: u64,
    stop: bool,
    worker_started: bool,
}

impl Inner {
    fn new(software: String) -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64
            ^ (u64::from(std::process::id()) << 17)
            ^ 0x9E37_79B9_7F4A_7C15;
        let mut inner = Self {
            software,
            cfg: PskReporterConfig::default(),
            session_id: 1,
            seq_num: 1,
            packets_sent: 0,
            spots_uploaded: 0,
            last_upload_utc: String::new(),
            last_upload_at: None,
            last_template_at: None,
            last_error: String::new(),
            last_dial_freq_hz: 0,
            pending: Vec::new(),
            seen: HashMap::new(),
            next_flush_at: None,
            rng_state: seed,
            stop: false,
            worker_started: false,
        };
        inner.session_id = inner.next_session_id();
        inner
    }

    fn next_rand_u64(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_session_id(&mut self) -> u32 {
        let id = (self.next_rand_u64() & 0xFFFF_FFFF) as u32;
        if id == 0 {
            1
        } else {
            id
        }
    }

    fn schedule_next_flush(&mut self) {
        let jitter_ms = self.next_rand_u64() % 30_000;
        let interval = self.cfg.interval_sec.clamp(60, 1800);
        self.next_flush_at =
            Some(Instant::now() + Duration::from_secs(interval) + Duration::from_millis(jitter_ms));
    }
}

/// Thread-safe background IPFIX uploader for PSKReporter.
pub struct PskReporterClient {
    shared: Arc<(Mutex<Inner>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl PskReporterClient {
    pub fn new(software_name: impl Into<String>) -> Self {
        Self {
            shared: Arc::new((Mutex::new(Inner::new(software_name.into())), Condvar::new())),
            worker: Mutex::new(None),
        }
    }

    fn ensure_worker(&self) {
        let (lock, _) = &*self.shared;
        let mut inner = lock.lock().unwrap();
        if inner.worker_started || inner.stop {
            return;
        }
        inner.worker_started = true;
        drop(inner);

        let shared = Arc::clone(&self.shared);
        if let Ok(handle) = thread::Builder::new()
            .name("pskreporter-uploader".into())
            .spawn(move || run_worker_loop(shared))
        {
            *self.worker.lock().unwrap() = Some(handle);
        }
    }

    pub fn update_config(&self, mut cfg: PskReporterConfig) {
        cfg.callsign = cfg.callsign.trim().to_ascii_uppercase();
        cfg.locator = cfg.locator.trim().to_ascii_uppercase();
        cfg.antenna = cfg.antenna.trim().to_owned();
        cfg.host = cfg.host.trim().to_owned();
        if cfg.host.is_empty() {
            cfg.host = DEFAULT_PSKR_HOST.to_owned();
        }
        if cfg.port == 0 {
            cfg.port = DEFAULT_PSKR_PORT;
        }
        cfg.interval_sec = cfg.interval_sec.clamp(60, 1800);

        let should_start = cfg.enabled;
        {
            let (lock, cv) = &*self.shared;
            let mut inner = lock.lock().unwrap();
            let identity_changed = cfg.callsign != inner.cfg.callsign
                || cfg.locator != inner.cfg.locator
                || cfg.antenna != inner.cfg.antenna
                || cfg.host != inner.cfg.host
                || cfg.port != inner.cfg.port;
            inner.cfg = cfg;
            if identity_changed {
                inner.packets_sent = 0;
                inner.last_template_at = None;
                inner.session_id = inner.next_session_id();
                inner.seq_num = 1;
            }
            if !inner.cfg.enabled {
                inner.pending.clear();
                inner.next_flush_at = None;
            } else if !inner.pending.is_empty() && inner.next_flush_at.is_none() {
                inner.schedule_next_flush();
            }
            cv.notify_all();
        }
        if should_start {
            self.ensure_worker();
        }
    }

    pub fn set_dial_freq_hz(&self, dial_freq_hz: u64) {
        if dial_freq_hz == 0 {
            return;
        }
        let (lock, _) = &*self.shared;
        let mut inner = lock.lock().unwrap();
        inner.last_dial_freq_hz = dial_freq_hz;
    }

    pub fn record_decode(
        &self,
        msg: &str,
        audio_freq_hz: f64,
        snr: f64,
        flow_start_seconds: u32,
        dial_freq_hz: u64,
    ) {
        let Some((sender_call, sender_grid)) = extract_ft8_spot(msg) else {
            return;
        };
        let audio = audio_freq_hz.round().max(0.0) as u64;
        let rf_hz = dial_freq_hz.saturating_add(audio);
        let snr_i8 = snr.round().clamp(-128.0, 127.0) as i8;

        let (lock, cv) = &*self.shared;
        let mut inner = lock.lock().unwrap();
        if dial_freq_hz > 0 {
            inner.last_dial_freq_hz = dial_freq_hz;
        }
        if !inner.cfg.enabled
            || inner.cfg.callsign.is_empty()
            || inner.cfg.locator.is_empty()
            || dial_freq_hz == 0
        {
            return;
        }
        if sender_call == inner.cfg.callsign {
            return;
        }

        let now = Instant::now();
        let band_key = (rf_hz / 1_000_000) as u32;
        if inner.seen.len() > 4096 {
            inner
                .seen
                .retain(|_, (ts, _)| now.saturating_duration_since(*ts) < DEDUP_WINDOW);
        }

        let dedup_key = (sender_call.clone(), band_key);
        let has_grid = !sender_grid.is_empty();
        if let Some(&(prev_ts, prev_has_grid)) = inner.seen.get(&dedup_key) {
            if now.saturating_duration_since(prev_ts) < DEDUP_WINDOW {
                if !(has_grid && !prev_has_grid) {
                    return;
                }
            }
        }
        inner.seen.insert(dedup_key, (now, has_grid));

        inner.pending.retain(|p| {
            !(p.sender_callsign == sender_call && (p.frequency_hz / 1_000_000) == band_key)
        });
        inner.pending.push(PskSpot {
            sender_callsign: sender_call,
            sender_locator: sender_grid,
            frequency_hz: rf_hz.min(u64::from(u32::MAX)) as u32,
            snr: snr_i8,
            mode: "FT8".to_owned(),
            flow_start_seconds,
        });

        if inner.next_flush_at.is_none() {
            inner.schedule_next_flush();
        }
        if inner.pending.len() >= MAX_BATCH_SPOTS {
            cv.notify_all();
        }
    }

    pub fn flush_now(&self, bypass_cooldown: bool) -> Result<usize, String> {
        {
            let (lock, _) = &*self.shared;
            let inner = lock.lock().unwrap();
            if !inner.cfg.enabled {
                return Err("PSKReporter upload is disabled".to_owned());
            }
            if inner.cfg.callsign.is_empty() || inner.cfg.locator.is_empty() {
                return Err("Configure receiver callsign and locator first".to_owned());
            }
            if inner.pending.is_empty() {
                return Ok(0);
            }
            if !bypass_cooldown {
                if let Some(last) = inner.last_upload_at {
                    let elapsed = last.elapsed();
                    if elapsed < MANUAL_FLUSH_COOLDOWN {
                        let wait_s = (MANUAL_FLUSH_COOLDOWN - elapsed).as_secs() + 1;
                        return Err(format!(
                            "Upload rate-limited; please wait {wait_s}s and try again"
                        ));
                    }
                }
            }
        }
        flush_pending(&self.shared)
    }

    pub fn status(&self) -> PskReporterStatus {
        let (lock, _) = &*self.shared;
        let inner = lock.lock().unwrap();
        let next_flush_in_sec = if inner.cfg.enabled && !inner.pending.is_empty() {
            inner
                .next_flush_at
                .map(|at| at.saturating_duration_since(Instant::now()).as_secs())
                .unwrap_or(0)
        } else {
            0
        };
        PskReporterStatus {
            enabled: inner.cfg.enabled,
            callsign: inner.cfg.callsign.clone(),
            locator: inner.cfg.locator.clone(),
            host: inner.cfg.host.clone(),
            port: inner.cfg.port,
            interval_sec: inner.cfg.interval_sec,
            pending_count: inner.pending.len(),
            uploaded_count: inner.spots_uploaded,
            packets_sent: inner.packets_sent,
            last_upload_utc: inner.last_upload_utc.clone(),
            last_error: inner.last_error.clone(),
            dial_freq_hz: inner.last_dial_freq_hz,
            next_flush_in_sec,
        }
    }

    pub fn shutdown(&self) {
        {
            let (lock, cv) = &*self.shared;
            let mut inner = lock.lock().unwrap();
            inner.stop = true;
            cv.notify_all();
        }
        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PskReporterClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker_loop(shared: Arc<(Mutex<Inner>, Condvar)>) {
    let (lock, cv) = &*shared;
    loop {
        let should_flush = {
            let inner = lock.lock().unwrap();
            if inner.stop {
                return;
            }
            if inner.cfg.enabled && !inner.pending.is_empty() {
                let now = Instant::now();
                if inner.pending.len() >= MAX_BATCH_SPOTS
                    || inner.next_flush_at.is_some_and(|at| now >= at)
                {
                    true
                } else {
                    let wait = inner
                        .next_flush_at
                        .map(|at| at.saturating_duration_since(now))
                        .unwrap_or(Duration::from_secs(5))
                        .min(Duration::from_secs(5));
                    let _ = cv.wait_timeout(inner, wait).unwrap();
                    false
                }
            } else {
                let _ = cv.wait_timeout(inner, Duration::from_secs(5)).unwrap();
                false
            }
        };
        if should_flush {
            let _ = flush_pending(&shared);
        }
    }
}

fn flush_pending(shared: &Arc<(Mutex<Inner>, Condvar)>) -> Result<usize, String> {
    let (lock, _) = &**shared;
    let sock = UdpSocket::bind("0.0.0.0:0")
        .map_err(|err| format!("Failed to bind local UDP socket for PSKReporter: {err}"))?;
    let mut total_sent = 0usize;

    loop {
        let (packet, batch_len, host, port, send_templates) = {
            let mut inner = lock.lock().unwrap();
            if !inner.cfg.enabled
                || inner.pending.is_empty()
                || inner.cfg.callsign.is_empty()
                || inner.cfg.locator.is_empty()
            {
                inner.next_flush_at = None;
                break;
            }

            let now_unix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as u32;
            let send_templates = inner.packets_sent < TEMPLATE_RESEND_PACKETS
                || inner
                    .last_template_at
                    .is_none_or(|t| t.elapsed() >= TEMPLATE_RESEND_INTERVAL);

            let mut count = inner.pending.len().min(MAX_BATCH_SPOTS);
            let mut packet = encode_ipfix_packet(
                &inner.cfg.callsign,
                &inner.cfg.locator,
                &inner.software,
                &inner.cfg.antenna,
                &inner.pending[..count],
                inner.seq_num,
                inner.session_id,
                send_templates,
                now_unix,
            );
            while packet.len() > MAX_PACKET_BYTES && count > 1 {
                count -= 1;
                packet = encode_ipfix_packet(
                    &inner.cfg.callsign,
                    &inner.cfg.locator,
                    &inner.software,
                    &inner.cfg.antenna,
                    &inner.pending[..count],
                    inner.seq_num,
                    inner.session_id,
                    send_templates,
                    now_unix,
                );
            }
            (
                packet,
                count,
                inner.cfg.host.clone(),
                inner.cfg.port,
                send_templates,
            )
        };

        if let Err(err) = sock.send_to(&packet, (host.as_str(), port)) {
            let msg = format!("PSKReporter UDP send failed ({host}:{port}): {err}");
            let mut inner = lock.lock().unwrap();
            inner.last_error = msg.clone();
            if !inner.pending.is_empty() {
                inner.schedule_next_flush();
            }
            return Err(msg);
        }

        let mut inner = lock.lock().unwrap();
        let drain_n = batch_len.min(inner.pending.len());
        inner.pending.drain(..drain_n);
        inner.seq_num = inner.seq_num.wrapping_add(drain_n as u32);
        inner.packets_sent += 1;
        inner.spots_uploaded += drain_n as u64;
        let now = Instant::now();
        inner.last_upload_at = Some(now);
        if send_templates {
            inner.last_template_at = Some(now);
        }
        inner.last_upload_utc = format_utc_now_hms();
        inner.last_error.clear();
        if inner.pending.is_empty() {
            inner.next_flush_at = None;
        } else {
            inner.schedule_next_flush();
        }
        total_sent += drain_n;

        if inner.pending.is_empty() {
            break;
        }
    }

    Ok(total_sent)
}

fn format_utc_now_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        % 86_400;
    format!(
        "{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipfix_packet_encodes_templates_and_mixed_spots() {
        let spots = vec![
            PskSpot {
                sender_callsign: "JA1FWS".to_owned(),
                sender_locator: "QM05".to_owned(),
                frequency_hz: 14_075_500,
                snr: -12,
                mode: "FT8".to_owned(),
                flow_start_seconds: 1_700_000_000,
            },
            PskSpot {
                sender_callsign: "VK3AMP".to_owned(),
                sender_locator: String::new(),
                frequency_hz: 14_075_200,
                snr: 4,
                mode: "FT8".to_owned(),
                flow_start_seconds: 1_700_000_000,
            },
        ];
        let pkt = encode_ipfix_packet(
            "BY5HB",
            "OL78",
            "ft8.rs",
            "Yagi 3el",
            &spots,
            1,
            0x1234_5678,
            true,
            1_700_000_015,
        );
        assert_eq!(pkt.len() % 4, 0);
        assert_eq!(u16::from_be_bytes([pkt[0], pkt[1]]), IPFIX_VERSION);
        assert_eq!(u16::from_be_bytes([pkt[2], pkt[3]]) as usize, pkt.len());
        assert_eq!(
            u32::from_be_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]),
            0x1234_5678
        );
        assert!(pkt.windows(6).any(|w| w == b"JA1FWS"));
        assert!(pkt.windows(6).any(|w| w == b"VK3AMP"));
        assert!(pkt.windows(4).any(|w| w == b"QM05"));
    }

    #[test]
    fn client_dedups_and_flushes_to_local_udp_listener() {
        let listener = UdpSocket::bind("127.0.0.1:0").unwrap();
        listener
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let port = listener.local_addr().unwrap().port();

        let client = PskReporterClient::new("ft8.rs-test");
        client.update_config(PskReporterConfig {
            enabled: true,
            callsign: "BY5HB".to_owned(),
            locator: "OL78".to_owned(),
            antenna: "Dipole".to_owned(),
            host: "127.0.0.1".to_owned(),
            port,
            interval_sec: 300,
        });

        // Own callsign ignored.
        client.record_decode("CQ BY5HB OL78", 1200.0, -5.0, 1_700_000_000, 14_074_000);
        assert_eq!(client.status().pending_count, 0);

        // First spot without grid, then upgraded with grid -> deduped to 1 spot.
        client.record_decode("BY5HB JA1FWS -10", 1500.0, -10.0, 1_700_000_000, 14_074_000);
        client.record_decode("CQ JA1FWS QM05", 1500.0, -8.0, 1_700_000_015, 14_074_000);
        // Repeat same callsign+band within 5m ignored.
        client.record_decode("CQ JA1FWS QM05", 1500.0, -7.0, 1_700_000_030, 14_074_000);
        assert_eq!(client.status().pending_count, 1);

        let sent = client.flush_now(true).unwrap();
        assert_eq!(sent, 1);

        let mut buf = [0u8; 2048];
        let (n, _) = listener.recv_from(&mut buf).unwrap();
        assert_eq!(u16::from_be_bytes([buf[0], buf[1]]), IPFIX_VERSION);
        assert_eq!(u16::from_be_bytes([buf[2], buf[3]]) as usize, n);
        assert!(buf[..n].windows(6).any(|w| w == b"JA1FWS"));
        assert!(buf[..n].windows(4).any(|w| w == b"QM05"));

        let st = client.status();
        assert_eq!(st.pending_count, 0);
        assert_eq!(st.uploaded_count, 1);
        assert_eq!(st.packets_sent, 1);
    }
}
