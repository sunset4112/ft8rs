//! Native FlexRadio SmartSDR TCP + VITA-49 DAX RX UDP audio capture.
//!
//! Connects directly to a FlexRadio 6000/8000 transceiver over the network,
//! subscribes to a DAX RX audio stream (`dax_rx`), receives VITA-49 packets
//! over UDP, and feeds 24 kHz samples into the standard `AudioCapture` /
//! `PeriodAccumulator` / `downsample_12k` FT8 decoding pipeline.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ft8rs::stream::session::{StreamDecodeConfig, StreamDecodedWithProvenance};
use ft8rs::stream::SlotTimestamp;

use crate::protocol::EngineEvent;
use crate::soundcard::{
    capture_now_ms, decode_capture_streaming_tagged, new_audio_inbox, record_dropped_block,
    set_capture_error, AudioCapture, AudioChunk, CaptureHealth, InputChannel,
    SoundcardFormatInfo,
};

pub const DEFAULT_FLEX_PORT: u16 = 4992;

const DAX_SAMPLE_RATE: u32 = 24_000;
const FLEX_OUI: u32 = 0x0000_1C2D;
const FLEX_INFO_CLASS: u16 = 0x534C;
const PACKET_CLASS_DISCOVERY: u16 = 0xFFFF;
const PACKET_CLASS_DAX_AUDIO: u16 = 0x03E3;
const PACKET_CLASS_DAX_REDUCED_BW: u16 = 0x0123;
const STREAM_ID_DISCOVERY: u32 = 0x0000_0800;

const FLEX_CAPTURE_QUEUE_CAP: usize = 1024;
const REORDER_WINDOW_PKTS: u8 = 6;
const STALE_RESYNC_THRESHOLD: u8 = 4;
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(2500);
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TCP_CMD_TIMEOUT: Duration = Duration::from_secs(5);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
pub struct FlexInputConfig {
    pub host: Option<String>,
    pub port: u16,
    pub dax_channel: u8,
    pub station: Option<String>,
    pub freq_mhz: Option<f64>,
    pub ant: String,
    pub udp_bind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlexConnectionInfo {
    pub host: String,
    pub port: u16,
    pub label: String,
    pub station: String,
    pub dax_channel: u8,
    pub slice_id: String,
    pub slice_letter: String,
    pub freq_mhz: String,
    pub mode: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlexLiveSlice {
    pub slice_id: String,
    pub slice_letter: String,
    pub freq_mhz: String,
    pub mode: String,
    pub dax_channel: u8,
}

#[derive(Clone, Debug)]
pub struct FlexDecodeOptions {
    pub host: Option<String>,
    pub port: u16,
    pub dax_channel: u8,
    pub station: Option<String>,
    pub freq_mhz: Option<f64>,
    pub ant: String,
    pub channel: InputChannel,
    pub udp_bind: String,
    pub config: StreamDecodeConfig,
    pub max_slots: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlexClientInfo {
    pub handle: String,
    pub client_id: String,
    pub program: String,
    pub station: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlexSliceInfo {
    pub index: u8,
    pub letter: String,
    pub freq_mhz: String,
    pub mode: String,
    pub dax: u8,
    pub client_handle: String,
    pub in_use: bool,
}

#[derive(Clone, Debug)]
pub struct FlexRadioInfo {
    pub ip: String,
    pub port: u16,
    pub model: String,
    pub serial: String,
    pub version: String,
    pub nickname: String,
    pub callsign: String,
    pub status: String,
    pub stations: Vec<FlexClientInfo>,
    pub slices: Vec<FlexSliceInfo>,
}

pub fn decode_flexradio_streaming_tagged<F, G>(
    options: FlexDecodeOptions,
    on_decode: F,
    on_slot_complete: G,
) -> Result<(), String>
where
    F: FnMut(SlotTimestamp, &StreamDecodedWithProvenance) -> Result<(), String>,
    G: FnMut(SlotTimestamp, usize) -> Result<(), String>,
{
    if options.max_slots == Some(0) {
        return Err("max_slots must be at least 1".to_owned());
    }
    let capture = start_flex_stream(&options)?;
    decode_capture_streaming_tagged(
        capture,
        options.config,
        options.max_slots,
        on_decode,
        on_slot_complete,
    )
}

/// Listen on UDP port 4992 for FlexRadio VITA-49 discovery broadcasts.
pub fn discover_flexradios(timeout: Duration) -> Result<Vec<FlexRadioInfo>, String> {
    let sock = UdpSocket::bind(("0.0.0.0", DEFAULT_FLEX_PORT)).map_err(|err| {
        if err.kind() == ErrorKind::AddrInUse {
            format!(
                "UDP port {DEFAULT_FLEX_PORT} is already in use (another FlexRadio client may be running); pass --host <IP> instead"
            )
        } else {
            format!("failed to bind UDP discovery port {DEFAULT_FLEX_PORT}: {err}")
        }
    })?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))
        .map_err(|err| format!("failed to configure UDP discovery socket timeout: {err}"))?;

    let deadline = Instant::now() + timeout;
    let mut radios = Vec::new();
    let mut seen = HashSet::new();
    let mut buf = [0u8; 4096];

    while Instant::now() < deadline {
        match sock.recv_from(&mut buf) {
            Ok((n, src)) => {
                if let Some(info) = parse_vita49_discovery(&buf[..n], src.ip().to_string()) {
                    let key = (info.serial.clone(), info.ip.clone());
                    if seen.insert(key) {
                        radios.push(info);
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(err) => return Err(format!("FlexRadio discovery read failed: {err}")),
        }
    }

    Ok(radios)
}

/// Query connected stations and active slices from a FlexRadio over SmartSDR TCP.
pub fn query_flexradio(
    host: &str,
    port: u16,
) -> Result<(Vec<FlexClientInfo>, Vec<FlexSliceInfo>), String> {
    let mut conn = SmartSdrConn::connect(host, port)?;
    conn.query_clients_and_slices()
}

/// Discover FlexRadios via UDP 4992 and enrich each with live stations and slices over TCP.
pub fn discover_flexradios_enriched(timeout: Duration) -> Result<Vec<FlexRadioInfo>, String> {
    let mut radios = discover_flexradios(timeout)?;
    for radio in &mut radios {
        if let Ok((stations, slices)) = query_flexradio(&radio.ip, radio.port) {
            radio.stations = stations;
            radio.slices = slices;
        }
    }
    Ok(radios)
}

pub(crate) struct FlexStream {
    stop: Arc<AtomicBool>,
    tcp_writer: Arc<Mutex<TcpStream>>,
    seq: Arc<AtomicU32>,
    stream_id: u32,
    created_slice: Option<u8>,
    tcp_thread: Option<JoinHandle<()>>,
    udp_thread: Option<JoinHandle<()>>,
}

impl Drop for FlexStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut tcp) = self.tcp_writer.lock() {
            let s1 = self.seq.fetch_add(1, Ordering::Relaxed);
            let _ = writeln!(tcp, "C{s1}|stream remove 0x{:08X}", self.stream_id);
            if let Some(slice_idx) = self.created_slice {
                let s2 = self.seq.fetch_add(1, Ordering::Relaxed);
                let _ = writeln!(tcp, "C{s2}|slice remove {slice_idx}");
            }
            let _ = tcp.flush();
            let _ = tcp.shutdown(Shutdown::Both);
        }
        if let Some(handle) = self.tcp_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.udp_thread.take() {
            let _ = handle.join();
        }
    }
}

fn start_flex_stream(options: &FlexDecodeOptions) -> Result<AudioCapture<FlexStream>, String> {
    let cfg = FlexInputConfig {
        host: options.host.clone(),
        port: options.port,
        dax_channel: options.dax_channel,
        station: options.station.clone(),
        freq_mhz: options.freq_mhz,
        ant: options.ant.clone(),
        udp_bind: options.udp_bind.clone(),
    };
    start_flex_stream_observed(&cfg, options.channel, None)
}

pub(crate) fn start_flex_stream_observed(
    options: &FlexInputConfig,
    channel: InputChannel,
    on_event: Option<Arc<dyn Fn(EngineEvent) + Send + Sync>>,
) -> Result<AudioCapture<FlexStream>, String> {
    if !(1..=8).contains(&options.dax_channel) {
        return Err(format!(
            "invalid DAX channel {} (expected 1..=8)",
            options.dax_channel
        ));
    }
    if options.freq_mhz.is_some() && options.station.is_some() {
        return Err("--freq and --station cannot be used together".to_owned());
    }
    if let Some(freq) = options.freq_mhz {
        if !freq.is_finite() || !(0.03..=60.0).contains(&freq) {
            return Err(format!(
                "invalid --freq {freq} MHz (expected 0.03..=60.0 MHz)"
            ));
        }
    }

    let (host, port, discovered_label) = resolve_radio_target(options.host.as_deref(), options.port)?;
    let mut conn = SmartSdrConn::connect(&host, port)?;
    let (clients, slices) = conn.query_clients_and_slices()?;

    let mut slices_map: BTreeMap<u8, FlexSliceInfo> =
        slices.iter().cloned().map(|s| (s.index, s)).collect();
    let mut created_slice = None;
    let mut target_client_handle = None;
    let mut initial_slice_state: Option<(String, String, String, String, u8)> = None;
    let resolved_station: String;
    let mode_summary;

    if let Some(freq) = options.freq_mhz {
        conn.send_command("client gui")?;
        conn.send_command("client program ft8rs")?;
        conn.send_command("client station ft8rs")?;
        let (_, slice_msg, _) = conn.send_command(&format!(
            "slice create freq={freq:.6} ant={} mode=DIGU",
            options.ant
        ))?;
        let slice_idx = parse_created_slice_index(&slice_msg)?;
        created_slice = Some(slice_idx);
        conn.send_command(&format!(
            "slice set {slice_idx} dax={} filter_lo=0 filter_hi=3000",
            options.dax_channel
        ))?;
        let freq_str = format!("{freq:.6}");
        let letter = if slice_idx < 26 {
            ((b'A' + slice_idx) as char).to_string()
        } else {
            slice_idx.to_string()
        };
        slices_map.insert(
            slice_idx,
            FlexSliceInfo {
                index: slice_idx,
                letter: letter.clone(),
                freq_mhz: freq_str.clone(),
                mode: "DIGU".to_owned(),
                dax: options.dax_channel,
                client_handle: String::new(),
                in_use: true,
            },
        );
        initial_slice_state = Some((
            slice_idx.to_string(),
            letter,
            freq_str.clone(),
            "DIGU".to_owned(),
            options.dax_channel,
        ));
        resolved_station = "ft8rs".to_owned();
        mode_summary = format!("standalone slice {slice_idx} ({freq_str} MHz DIGU)");
    } else {
        let Some(client) = select_target_client(
            &clients,
            &slices,
            options.dax_channel,
            options.station.as_deref(),
        )?
        else {
            return Err(
                "No SmartSDR GUI station is currently connected to the radio; start SmartSDR or pass --freq <MHz> for standalone headless receive"
                    .to_owned(),
            );
        };
        conn.send_command(&format!("client bind client_id={}", client.client_id))?;
        target_client_handle = Some(client.handle.clone());
        resolved_station = client.station.clone();

        let matching_slice = slices.iter().find(|s| {
            s.in_use
                && s.dax == options.dax_channel
                && handles_match(&s.client_handle, &client.handle)
        });
        mode_summary = match matching_slice {
            Some(s) => {
                let label = if s.letter.is_empty() {
                    s.index.to_string()
                } else {
                    s.letter.clone()
                };
                initial_slice_state = Some((
                    s.index.to_string(),
                    label,
                    s.freq_mhz.clone(),
                    s.mode.clone(),
                    s.dax,
                ));
                format!(
                    "station '{}' slice {} ({} MHz {})",
                    client.station, s.letter, s.freq_mhz, s.mode
                )
            }
            None => format!(
                "station '{}' (no active slice currently routed to DAX {})",
                client.station, options.dax_channel
            ),
        };
    }

    let udp_bind = if options.udp_bind.trim().is_empty() {
        "0.0.0.0:0"
    } else {
        options.udp_bind.as_str()
    };
    let udp = UdpSocket::bind(udp_bind).map_err(|err| {
        format!(
            "failed to bind local UDP socket '{udp_bind}': {err}"
        )
    })?;
    udp.set_read_timeout(Some(Duration::from_millis(200)))
        .map_err(|err| format!("failed to configure UDP socket timeout: {err}"))?;
    let local_port = udp
        .local_addr()
        .map_err(|err| format!("failed to query local UDP port: {err}"))?
        .port();

    conn.send_command(&format!("client udpport {local_port}"))?;
    let (_, stream_msg, _) = conn.send_command(&format!(
        "stream create type=dax_rx dax_channel={}",
        options.dax_channel
    ))?;
    let stream_id = parse_hex_stream_id(&stream_msg)?;

    eprintln!(
        "Connected to FlexRadio {discovered_label}({host}:{port}), {mode_summary}, DAX {} -> stream 0x{stream_id:08X} on UDP :{local_port}",
        options.dax_channel
    );

    if let Some(cb) = &on_event {
        let (slice_id, slice_letter, freq_mhz, mode) = match &initial_slice_state {
            Some((id, letter, freq, mode, _)) => {
                (id.clone(), letter.clone(), freq.clone(), mode.clone())
            }
            None => (String::new(), String::new(), String::new(), String::new()),
        };
        cb(EngineEvent::FlexConnected(FlexConnectionInfo {
            host: host.clone(),
            port,
            label: discovered_label.trim().to_owned(),
            station: resolved_station,
            dax_channel: options.dax_channel,
            slice_id,
            slice_letter,
            freq_mhz,
            mode,
        }));
    }

    let (reader_stream, seq_val) = conn.into_parts();
    let tcp_writer = Arc::new(Mutex::new(
        reader_stream
            .try_clone()
            .map_err(|err| format!("failed to clone TCP control socket: {err}"))?,
    ));
    let seq = Arc::new(AtomicU32::new(seq_val));
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, health, inbox) = new_audio_inbox(FLEX_CAPTURE_QUEUE_CAP);

    let tcp_thread = spawn_tcp_monitor_thread(
        reader_stream,
        Arc::clone(&tcp_writer),
        Arc::clone(&seq),
        Arc::clone(&stop),
        Arc::clone(&health),
        stream_id,
        slices_map,
        target_client_handle,
        created_slice,
        options.dax_channel,
        initial_slice_state,
        on_event,
    );
    let udp_thread = spawn_udp_audio_thread(
        udp,
        stream_id,
        channel,
        tx,
        Arc::clone(&stop),
        Arc::clone(&health),
    );

    let flex_stream = FlexStream {
        stop,
        tcp_writer,
        seq,
        stream_id,
        created_slice,
        tcp_thread: Some(tcp_thread),
        udp_thread: Some(udp_thread),
    };

    Ok(AudioCapture {
        stream: flex_stream,
        rx: inbox,
        format: SoundcardFormatInfo {
            channels: 2,
            sample_rate: DAX_SAMPLE_RATE,
            sample_format: "f32-be (VITA-49 DAX)".to_owned(),
        },
        device_name: format!("flex://{host}:{port}/dax{}", options.dax_channel),
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_tcp_monitor_thread(
    reader_stream: TcpStream,
    tcp_writer: Arc<Mutex<TcpStream>>,
    seq: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    health: Arc<CaptureHealth>,
    stream_id: u32,
    mut slices_map: BTreeMap<u8, FlexSliceInfo>,
    target_client_handle: Option<String>,
    created_slice: Option<u8>,
    dax_channel: u8,
    mut last_slice_state: Option<(String, String, String, String, u8)>,
    on_event: Option<Arc<dyn Fn(EngineEvent) + Send + Sync>>,
) -> JoinHandle<()> {
    let stream_prefix_upper = format!("stream 0x{stream_id:08X}");
    let stream_prefix_lower = format!("stream 0x{stream_id:08x}");

    thread::spawn(move || {
        let _ = reader_stream.set_read_timeout(Some(Duration::from_millis(500)));
        let mut reader = BufReader::new(reader_stream);
        let mut last_ping = Instant::now();
        let mut line = String::new();

        while !stop.load(Ordering::Acquire) {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    if !stop.load(Ordering::Acquire) {
                        set_capture_error("FlexRadio TCP connection closed", &health);
                    }
                    break;
                }
                Ok(_) => {
                    let trimmed = line.trim();
                    if (trimmed.contains(&stream_prefix_upper)
                        || trimmed.contains(&stream_prefix_lower))
                        && trimmed.contains("removed")
                    {
                        if !stop.load(Ordering::Acquire) {
                            set_capture_error(
                                format!("FlexRadio removed DAX stream 0x{stream_id:08X}"),
                                &health,
                            );
                        }
                        break;
                    }
                    if trimmed.starts_with('S') {
                        if let Some((_, body)) = trimmed.split_once('|') {
                            if body.starts_with("slice ") {
                                apply_slice_update(&mut slices_map, body);
                                let active = match created_slice {
                                    Some(idx) => slices_map.get(&idx).filter(|s| s.in_use),
                                    None => slices_map.values().find(|s| {
                                        s.in_use
                                            && s.dax == dax_channel
                                            && target_client_handle
                                                .as_deref()
                                                .is_none_or(|h| handles_match(&s.client_handle, h))
                                    }),
                                };
                                if let Some(s) = active {
                                    if !s.freq_mhz.is_empty() {
                                        let label = if s.letter.is_empty() {
                                            s.index.to_string()
                                        } else {
                                            s.letter.clone()
                                        };
                                        let next_state = (
                                            s.index.to_string(),
                                            label,
                                            s.freq_mhz.clone(),
                                            s.mode.clone(),
                                            s.dax,
                                        );
                                        if last_slice_state.as_ref() != Some(&next_state) {
                                            eprintln!(
                                                "FlexRadio slice update: slice {} ({} MHz {}) DAX {}",
                                                next_state.1,
                                                next_state.2,
                                                next_state.3,
                                                next_state.4
                                            );
                                            if let Some(cb) = &on_event {
                                                cb(EngineEvent::FlexSliceUpdated(FlexLiveSlice {
                                                    slice_id: next_state.0.clone(),
                                                    slice_letter: next_state.1.clone(),
                                                    freq_mhz: next_state.2.clone(),
                                                    mode: next_state.3.clone(),
                                                    dax_channel: next_state.4,
                                                }));
                                            }
                                            last_slice_state = Some(next_state);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(err) => {
                    if !stop.load(Ordering::Acquire) {
                        set_capture_error(format!("FlexRadio TCP error: {err}"), &health);
                    }
                    break;
                }
            }

            if last_ping.elapsed() >= KEEPALIVE_INTERVAL && !stop.load(Ordering::Acquire) {
                if let Ok(mut writer) = tcp_writer.lock() {
                    let ping_seq = seq.fetch_add(1, Ordering::Relaxed);
                    if let Err(err) = writeln!(writer, "C{ping_seq}|ping") {
                        if !stop.load(Ordering::Acquire) {
                            set_capture_error(
                                format!("FlexRadio TCP keepalive failed: {err}"),
                                &health,
                            );
                        }
                        break;
                    }
                    let _ = writer.flush();
                }
                last_ping = Instant::now();
            }
        }
    })
}

struct VitaReorderBuffer {
    next_seq: Option<u8>,
    slots: [Option<DecodedAudioPacket>; 16],
    last_frame_len: usize,
    stale_run: u8,
}

impl VitaReorderBuffer {
    fn new() -> Self {
        Self {
            next_seq: None,
            slots: [const { None }; 16],
            last_frame_len: 0,
            stale_run: 0,
        }
    }

    fn push(&mut self, pkt: DecodedAudioPacket) -> Vec<DecodedAudioPacket> {
        if pkt.samples.is_empty() {
            return Vec::new();
        }
        self.last_frame_len = pkt.samples.len();
        let seq = pkt.pkt_count & 0x0F;

        let Some(mut expected) = self.next_seq else {
            self.next_seq = Some((seq + 1) & 0x0F);
            self.stale_run = 0;
            return vec![pkt];
        };

        let mut out = Vec::new();
        let delta = seq.wrapping_sub(expected) & 0x0F;

        if delta == 0 {
            self.stale_run = 0;
            out.push(pkt);
            expected = (expected + 1) & 0x0F;
            while let Some(buffered) = self.slots[expected as usize].take() {
                out.push(buffered);
                expected = (expected + 1) & 0x0F;
            }
            self.next_seq = Some(expected);
        } else if delta <= 7 {
            self.stale_run = 0;
            self.slots[seq as usize] = Some(pkt);
            while (seq.wrapping_sub(expected) & 0x0F) >= REORDER_WINDOW_PKTS {
                if let Some(buffered) = self.slots[expected as usize].take() {
                    out.push(buffered);
                } else {
                    out.push(DecodedAudioPacket {
                        pkt_count: expected,
                        samples: vec![0.0; self.last_frame_len],
                        channel_peaks: vec![0.0],
                    });
                }
                expected = (expected + 1) & 0x0F;
            }
            while let Some(buffered) = self.slots[expected as usize].take() {
                out.push(buffered);
                expected = (expected + 1) & 0x0F;
            }
            self.next_seq = Some(expected);
        } else {
            self.stale_run = self.stale_run.saturating_add(1);
            if self.stale_run >= STALE_RESYNC_THRESHOLD {
                self.slots = [const { None }; 16];
                self.stale_run = 0;
                self.next_seq = Some((seq + 1) & 0x0F);
                out.push(pkt);
            }
        }

        out
    }
}

fn spawn_udp_audio_thread(
    udp: UdpSocket,
    stream_id: u32,
    channel: InputChannel,
    tx: std::sync::mpsc::SyncSender<AudioChunk>,
    stop: Arc<AtomicBool>,
    health: Arc<CaptureHealth>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut reorder = VitaReorderBuffer::new();

        while !stop.load(Ordering::Acquire) {
            let n = match udp.recv(&mut buf) {
                Ok(n) => n,
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(err) => {
                    if !stop.load(Ordering::Acquire) {
                        set_capture_error(format!("FlexRadio UDP receive failed: {err}"), &health);
                    }
                    break;
                }
            };

            let Some(decoded) = parse_vita49_dax_audio(&buf[..n], stream_id, channel) else {
                continue;
            };

            for ready in reorder.push(decoded) {
                let chunk = AudioChunk {
                    samples: ready.samples,
                    capture_ms: capture_now_ms(),
                    captured_at: Instant::now(),
                    channel_peaks: ready.channel_peaks,
                    xruns: 0,
                };
                if tx.try_send(chunk).is_err() {
                    record_dropped_block(&health);
                }
            }
        }
    })
}

fn resolve_radio_target(
    host: Option<&str>,
    port: u16,
) -> Result<(String, u16, String), String> {
    if let Some(host) = host {
        return Ok((host.to_owned(), port, String::new()));
    }
    let radios = discover_flexradios(DISCOVERY_TIMEOUT)?;
    match radios.len() {
        0 => Err(
            "No FlexRadio discovered on UDP port 4992 within 2.5s; verify the radio is on the same LAN or pass --host <IP>"
                .to_owned(),
        ),
        1 => {
            let r = &radios[0];
            let label = if r.nickname.is_empty() {
                format!("{} ", r.model)
            } else {
                format!("{} '{}' ", r.model, r.nickname)
            };
            let target_port = if port == DEFAULT_FLEX_PORT { r.port } else { port };
            Ok((r.ip.clone(), target_port, label))
        }
        _ => {
            let list = radios
                .iter()
                .map(|r| format!("{} ({} '{}')", r.ip, r.model, r.nickname))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "Multiple FlexRadios discovered: {list}; pass --host <IP> to select one"
            ))
        }
    }
}

struct SmartSdrConn {
    reader: BufReader<TcpStream>,
    next_seq: u32,
}

impl SmartSdrConn {
    fn connect(host: &str, port: u16) -> Result<Self, String> {
        let addr = resolve_tcp_addr(host, port)?;
        let stream = TcpStream::connect_timeout(&addr, TCP_CONNECT_TIMEOUT).map_err(|err| {
            format!("failed to connect to FlexRadio at {host}:{port}: {err}")
        })?;
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(TCP_CMD_TIMEOUT))
            .map_err(|err| format!("failed to set TCP read timeout: {err}"))?;
        stream
            .set_write_timeout(Some(TCP_CMD_TIMEOUT))
            .map_err(|err| format!("failed to set TCP write timeout: {err}"))?;

        let mut conn = Self {
            reader: BufReader::new(stream),
            next_seq: 1,
        };
        conn.read_banner()?;
        Ok(conn)
    }

    fn read_banner(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + TCP_CMD_TIMEOUT;
        let mut saw_handle = false;
        while Instant::now() < deadline {
            let mut line = String::new();
            let n = self
                .reader
                .read_line(&mut line)
                .map_err(|err| format!("failed reading FlexRadio greeting: {err}"))?;
            if n == 0 {
                return Err("FlexRadio closed TCP connection during handshake".to_owned());
            }
            let trimmed = line.trim();
            if trimmed.starts_with('H') && trimmed.len() > 1 {
                saw_handle = true;
                break;
            }
        }
        if !saw_handle {
            return Err("timed out waiting for FlexRadio handle ('H...')".to_owned());
        }
        Ok(())
    }

    fn send_command(&mut self, cmd: &str) -> Result<(u32, String, Vec<String>), String> {
        let seq = self.next_seq;
        self.next_seq += 1;

        {
            let writer = self.reader.get_mut();
            writeln!(writer, "C{seq}|{cmd}")
                .and_then(|()| writer.flush())
                .map_err(|err| format!("failed sending SmartSDR command '{cmd}': {err}"))?;
        }

        let response_prefix = format!("R{seq}|");
        let deadline = Instant::now() + TCP_CMD_TIMEOUT;
        let mut status_lines = Vec::new();

        while Instant::now() < deadline {
            let mut line = String::new();
            match self.reader.read_line(&mut line) {
                Ok(0) => {
                    return Err(format!(
                        "FlexRadio closed TCP connection while waiting for '{cmd}'"
                    ));
                }
                Ok(_) => {
                    let trimmed = line.trim();
                    if let Some(rest) = trimmed.strip_prefix(&response_prefix) {
                        let mut parts = rest.splitn(2, '|');
                        let code_hex = parts.next().unwrap_or("");
                        let msg = parts.next().unwrap_or("").to_owned();
                        let code = u32::from_str_radix(code_hex.trim(), 16).unwrap_or(u32::MAX);
                        if code != 0 {
                            return Err(format!(
                                "FlexRadio command '{cmd}' failed (0x{code_hex}): {msg}"
                            ));
                        }
                        return Ok((code, msg, status_lines));
                    } else if trimmed.starts_with('S') {
                        status_lines.push(trimmed.to_owned());
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(err) => {
                    return Err(format!("failed reading response for '{cmd}': {err}"));
                }
            }
        }

        Err(format!("timed out waiting for FlexRadio response to '{cmd}'"))
    }

    fn query_clients_and_slices(&mut self) -> Result<(Vec<FlexClientInfo>, Vec<FlexSliceInfo>), String> {
        let (_, _, client_lines) = self.send_command("sub client all")?;
        let (_, _, slice_lines) = self.send_command("sub slice all")?;

        let mut clients_by_handle = BTreeMap::new();
        let mut slices_by_index = BTreeMap::new();

        for line in client_lines.iter().chain(slice_lines.iter()) {
            let Some((_, body)) = line.split_once('|') else {
                continue;
            };
            if body.starts_with("client ") {
                match parse_client_status(body) {
                    ClientStatusUpdate::Connected(info) => {
                        clients_by_handle.insert(info.handle.clone(), info);
                    }
                    ClientStatusUpdate::Disconnected(handle) => {
                        clients_by_handle.remove(&handle);
                    }
                    ClientStatusUpdate::Ignore => {}
                }
            } else if body.starts_with("slice ") {
                if let Some(slice) = parse_slice_status(body) {
                    if slice.in_use {
                        slices_by_index.insert(slice.index, slice);
                    } else {
                        slices_by_index.remove(&slice.index);
                    }
                }
            }
        }

        Ok((
            clients_by_handle.into_values().collect(),
            slices_by_index.into_values().collect(),
        ))
    }

    fn into_parts(self) -> (TcpStream, u32) {
        (self.reader.into_inner(), self.next_seq)
    }
}

fn resolve_tcp_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
    (host, port)
        .to_socket_addrs()
        .map_err(|err| format!("failed to resolve '{host}:{port}': {err}"))?
        .next()
        .ok_or_else(|| format!("no address resolved for '{host}:{port}'"))
}

enum ClientStatusUpdate {
    Connected(FlexClientInfo),
    Disconnected(String),
    Ignore,
}

fn parse_client_status(body: &str) -> ClientStatusUpdate {
    let mut tokens = body.split_whitespace();
    let Some("client") = tokens.next() else {
        return ClientStatusUpdate::Ignore;
    };
    let Some(raw_handle) = tokens.next() else {
        return ClientStatusUpdate::Ignore;
    };
    let handle = normalize_handle(raw_handle);
    let Some(state) = tokens.next() else {
        return ClientStatusUpdate::Ignore;
    };
    if state == "disconnected" {
        return ClientStatusUpdate::Disconnected(handle);
    }
    if state != "connected" {
        return ClientStatusUpdate::Ignore;
    }

    let mut client_id = String::new();
    let mut program = String::new();
    let mut station = String::new();
    for tok in tokens {
        if let Some((k, v)) = tok.split_once('=') {
            match k {
                "client_id" => client_id = v.to_owned(),
                "program" => program = v.to_owned(),
                "station" => station = v.to_owned(),
                _ => {}
            }
        }
    }
    if client_id.is_empty() {
        return ClientStatusUpdate::Ignore;
    }
    ClientStatusUpdate::Connected(FlexClientInfo {
        handle,
        client_id,
        program,
        station,
    })
}

fn apply_slice_update(slices: &mut BTreeMap<u8, FlexSliceInfo>, body: &str) -> Option<FlexSliceInfo> {
    let mut tokens = body.split_whitespace();
    if tokens.next()? != "slice" {
        return None;
    }
    let index: u8 = tokens.next()?.parse().ok()?;
    let mut entry = slices.get(&index).cloned().unwrap_or(FlexSliceInfo {
        index,
        letter: String::new(),
        freq_mhz: String::new(),
        mode: String::new(),
        dax: 0,
        client_handle: String::new(),
        in_use: true,
    });

    for tok in tokens {
        let Some((k, v)) = tok.split_once('=') else {
            continue;
        };
        match k {
            "in_use" => entry.in_use = v != "0",
            "index_letter" => entry.letter = v.to_owned(),
            "RF_frequency" | "freq" => entry.freq_mhz = v.to_owned(),
            "mode" => entry.mode = v.to_owned(),
            "dax" => entry.dax = v.parse().unwrap_or(0),
            "client_handle" => entry.client_handle = normalize_handle(v),
            _ => {}
        }
    }

    if entry.in_use {
        slices.insert(index, entry.clone());
    } else {
        slices.remove(&index);
    }
    Some(entry)
}

fn parse_slice_status(body: &str) -> Option<FlexSliceInfo> {
    let mut tokens = body.split_whitespace();
    if tokens.next()? != "slice" {
        return None;
    }
    let index: u8 = tokens.next()?.parse().ok()?;
    let mut letter = String::new();
    let mut freq_mhz = String::new();
    let mut mode = String::new();
    let mut dax = 0u8;
    let mut client_handle = String::new();
    let mut in_use = true;

    for tok in tokens {
        let Some((k, v)) = tok.split_once('=') else {
            continue;
        };
        match k {
            "in_use" => in_use = v != "0",
            "index_letter" => letter = v.to_owned(),
            "RF_frequency" | "freq" => freq_mhz = v.to_owned(),
            "mode" => mode = v.to_owned(),
            "dax" => dax = v.parse().unwrap_or(0),
            "client_handle" => client_handle = normalize_handle(v),
            _ => {}
        }
    }

    Some(FlexSliceInfo {
        index,
        letter,
        freq_mhz,
        mode,
        dax,
        client_handle,
        in_use,
    })
}

fn select_target_client(
    clients: &[FlexClientInfo],
    slices: &[FlexSliceInfo],
    dax_channel: u8,
    station: Option<&str>,
) -> Result<Option<FlexClientInfo>, String> {
    if let Some(sel) = station {
        let sel_trimmed = sel.trim();
        let sel_norm = normalize_handle(sel_trimmed);
        let found = clients.iter().find(|c| {
            c.station.eq_ignore_ascii_case(sel_trimmed)
                || c.client_id.eq_ignore_ascii_case(sel_trimmed)
                || c.handle.eq_ignore_ascii_case(&sel_norm)
        });
        return match found {
            Some(c) => Ok(Some(c.clone())),
            None => {
                let avail = if clients.is_empty() {
                    "none".to_owned()
                } else {
                    clients
                        .iter()
                        .map(|c| format!("'{}' ({})", c.station, c.program))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                Err(format!(
                    "FlexRadio station '{sel_trimmed}' not found; connected stations: {avail}"
                ))
            }
        };
    }

    if let Some(slice) = slices.iter().find(|s| s.in_use && s.dax == dax_channel) {
        if let Some(client) = clients
            .iter()
            .find(|c| handles_match(&c.handle, &slice.client_handle))
        {
            return Ok(Some(client.clone()));
        }
    }

    match clients.len() {
        0 => Ok(None),
        1 => Ok(Some(clients[0].clone())),
        _ => {
            let avail = clients
                .iter()
                .map(|c| format!("'{}' ({})", c.station, c.program))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "Multiple FlexRadio stations connected ({avail}) and none uniquely owns DAX {dax_channel}; pass --station <NAME>"
            ))
        }
    }
}

fn normalize_handle(raw: &str) -> String {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if let Ok(val) = u32::from_str_radix(hex, 16) {
        format!("0x{val:08X}")
    } else {
        trimmed.to_owned()
    }
}

fn handles_match(a: &str, b: &str) -> bool {
    normalize_handle(a).eq_ignore_ascii_case(&normalize_handle(b))
}

fn parse_hex_stream_id(msg: &str) -> Result<u32, String> {
    let token = msg
        .split_whitespace()
        .next()
        .ok_or_else(|| format!("empty stream ID response from FlexRadio: '{msg}'"))?;
    let hex = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
        .unwrap_or(token);
    u32::from_str_radix(hex, 16)
        .map_err(|err| format!("invalid hex stream ID '{msg}' from FlexRadio: {err}"))
}

fn parse_created_slice_index(msg: &str) -> Result<u8, String> {
    let token = msg
        .split_whitespace()
        .last()
        .ok_or_else(|| format!("empty slice create response from FlexRadio: '{msg}'"))?;
    token
        .parse::<u8>()
        .map_err(|err| format!("invalid slice index '{msg}' from FlexRadio: {err}"))
}

struct Vita49Packet<'a> {
    pkt_count: u8,
    stream_id: Option<u32>,
    oui: Option<u32>,
    info_class: Option<u16>,
    packet_class: Option<u16>,
    payload: &'a [u8],
}

fn parse_vita49_packet(buf: &[u8]) -> Option<Vita49Packet<'_>> {
    if buf.len() < 4 {
        return None;
    }
    let w0 = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let pkt_type = ((w0 >> 28) & 0x0F) as u8;
    let has_class = ((w0 >> 27) & 0x01) != 0;
    let has_trailer = ((w0 >> 26) & 0x01) != 0;
    let tsi_type = ((w0 >> 22) & 0x03) as u8;
    let tsf_type = ((w0 >> 20) & 0x03) as u8;
    let pkt_count = ((w0 >> 16) & 0x0F) as u8;
    let pkt_words = (w0 & 0xFFFF) as usize;

    let pkt_bytes = pkt_words.checked_mul(4)?;
    if pkt_words == 0 || buf.len() < pkt_bytes {
        return None;
    }

    let mut offset = 4usize;
    let has_stream_id = matches!(pkt_type, 1 | 3 | 4 | 5);
    let stream_id = if has_stream_id {
        if offset + 4 > pkt_bytes {
            return None;
        }
        let sid = u32::from_be_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]);
        offset += 4;
        Some(sid)
    } else {
        None
    };

    let (oui, info_class, packet_class) = if has_class {
        if offset + 8 > pkt_bytes {
            return None;
        }
        let oui = u32::from_be_bytes([0, buf[offset + 1], buf[offset + 2], buf[offset + 3]]);
        let info_class = u16::from_be_bytes([buf[offset + 4], buf[offset + 5]]);
        let packet_class = u16::from_be_bytes([buf[offset + 6], buf[offset + 7]]);
        offset += 8;
        (Some(oui), Some(info_class), Some(packet_class))
    } else {
        (None, None, None)
    };

    if tsi_type != 0 {
        offset += 4;
    }
    if tsf_type != 0 {
        offset += 8;
    }

    let trailer_bytes = if has_trailer { 4 } else { 0 };
    if offset + trailer_bytes > pkt_bytes {
        return None;
    }

    Some(Vita49Packet {
        pkt_count,
        stream_id,
        oui,
        info_class,
        packet_class,
        payload: &buf[offset..pkt_bytes - trailer_bytes],
    })
}

pub(crate) fn parse_vita49_discovery(buf: &[u8], src_ip: String) -> Option<FlexRadioInfo> {
    let pkt = parse_vita49_packet(buf)?;
    if pkt.stream_id != Some(STREAM_ID_DISCOVERY)
        || pkt.oui != Some(FLEX_OUI)
        || pkt.info_class != Some(FLEX_INFO_CLASS)
        || pkt.packet_class != Some(PACKET_CLASS_DISCOVERY)
    {
        return None;
    }

    let text = std::str::from_utf8(pkt.payload)
        .ok()?
        .trim_end_matches('\0');
    let mut ip = src_ip;
    let mut port = DEFAULT_FLEX_PORT;
    let mut model = String::new();
    let mut serial = String::new();
    let mut version = String::new();
    let mut nickname = String::new();
    let mut callsign = String::new();
    let mut status = String::new();

    for tok in text.split_whitespace() {
        let Some((k, v)) = tok.split_once('=') else {
            continue;
        };
        match k {
            "ip" if !v.is_empty() => ip = v.to_owned(),
            "port" => port = v.parse().unwrap_or(DEFAULT_FLEX_PORT),
            "model" => model = v.to_owned(),
            "serial" => serial = v.to_owned(),
            "version" => version = v.to_owned(),
            "nickname" => nickname = v.to_owned(),
            "callsign" => callsign = v.to_owned(),
            "status" => status = v.to_owned(),
            _ => {}
        }
    }

    if model.is_empty() && serial.is_empty() {
        return None;
    }

    Some(FlexRadioInfo {
        ip,
        port,
        model,
        serial,
        version,
        nickname,
        callsign,
        status,
        stations: Vec::new(),
        slices: Vec::new(),
    })
}

struct DecodedAudioPacket {
    pkt_count: u8,
    samples: Vec<f32>,
    channel_peaks: Vec<f32>,
}

fn parse_vita49_dax_audio(
    buf: &[u8],
    expected_stream_id: u32,
    channel: InputChannel,
) -> Option<DecodedAudioPacket> {
    let pkt = parse_vita49_packet(buf)?;
    if pkt.stream_id != Some(expected_stream_id)
        || pkt.oui != Some(FLEX_OUI)
        || pkt.info_class != Some(FLEX_INFO_CLASS)
    {
        return None;
    }

    match pkt.packet_class {
        Some(PACKET_CLASS_DAX_AUDIO) => {
            if pkt.payload.len() % 8 != 0 {
                return None;
            }
            let frames = pkt.payload.len() / 8;
            let mut samples = Vec::with_capacity(frames);
            let mut peak_l = 0.0f32;
            let mut peak_r = 0.0f32;
            for frame in pkt.payload.chunks_exact(8) {
                let raw_l = f32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]);
                let raw_r = f32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]]);
                let l = if raw_l.is_finite() { raw_l } else { 0.0 };
                let r = if raw_r.is_finite() { raw_r } else { 0.0 };
                peak_l = peak_l.max(l.abs());
                peak_r = peak_r.max(r.abs());
                let folded = match channel {
                    InputChannel::Mono | InputChannel::Left => l,
                    InputChannel::Right => r,
                    InputChannel::Mix => 0.5 * (l + r),
                };
                samples.push(folded);
            }
            Some(DecodedAudioPacket {
                pkt_count: pkt.pkt_count,
                samples,
                channel_peaks: vec![peak_l, peak_r],
            })
        }
        Some(PACKET_CLASS_DAX_REDUCED_BW) => {
            if pkt.payload.len() % 2 != 0 {
                return None;
            }
            let frames = pkt.payload.len() / 2;
            let mut samples = Vec::with_capacity(frames);
            let mut peak = 0.0f32;
            for bytes in pkt.payload.chunks_exact(2) {
                let s = i16::from_be_bytes([bytes[0], bytes[1]]) as f32 / 32768.0;
                peak = peak.max(s.abs());
                samples.push(s);
            }
            Some(DecodedAudioPacket {
                pkt_count: pkt.pkt_count,
                samples,
                channel_peaks: vec![peak],
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_vita49_packet(
        pkt_type: u8,
        pkt_count: u8,
        has_trailer: bool,
        stream_id: u32,
        packet_class: u16,
        payload: &[u8],
    ) -> Vec<u8> {
        let header_words = 7usize; // w0 + sid + oui + ic/pc + tsi + tsf(2)
        let trailer_words = usize::from(has_trailer);
        assert_eq!(payload.len() % 4, 0);
        let total_words = header_words + payload.len() / 4 + trailer_words;
        let w0 = ((u32::from(pkt_type) & 0x0F) << 28)
            | (1 << 27)
            | (u32::from(has_trailer) << 26)
            | (1 << 22)
            | (1 << 20)
            | ((u32::from(pkt_count) & 0x0F) << 16)
            | (total_words as u32 & 0xFFFF);

        let mut out = Vec::with_capacity(total_words * 4);
        out.extend_from_slice(&w0.to_be_bytes());
        out.extend_from_slice(&stream_id.to_be_bytes());
        out.extend_from_slice(&FLEX_OUI.to_be_bytes());
        let ic_pc = (u32::from(FLEX_INFO_CLASS) << 16) | u32::from(packet_class);
        out.extend_from_slice(&ic_pc.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes()); // tsi
        out.extend_from_slice(&0u64.to_be_bytes()); // tsf
        out.extend_from_slice(payload);
        if has_trailer {
            out.extend_from_slice(&0u32.to_be_bytes());
        }
        out
    }

    #[test]
    fn vita49_dax_audio_decodes_be_stereo_channels_and_sanitizes_nonfinite() {
        let mut payload = Vec::new();
        for (l, r) in [(0.25f32, -0.75f32), (f32::NAN, 0.5f32)] {
            payload.extend_from_slice(&l.to_be_bytes());
            payload.extend_from_slice(&r.to_be_bytes());
        }
        let pkt = build_vita49_packet(3, 9, true, 0x0400_000A, PACKET_CLASS_DAX_AUDIO, &payload);

        let mono = parse_vita49_dax_audio(&pkt, 0x0400_000A, InputChannel::Mono).unwrap();
        assert_eq!(mono.pkt_count, 9);
        assert_eq!(mono.samples, [0.25, 0.0]);
        assert_eq!(mono.channel_peaks, [0.25, 0.75]);

        let right = parse_vita49_dax_audio(&pkt, 0x0400_000A, InputChannel::Right).unwrap();
        assert_eq!(right.samples, [-0.75, 0.5]);

        let mix = parse_vita49_dax_audio(&pkt, 0x0400_000A, InputChannel::Mix).unwrap();
        assert_eq!(mix.samples, [-0.25, 0.25]);

        assert!(parse_vita49_dax_audio(&pkt, 0x0400_000B, InputChannel::Mono).is_none());
        assert!(
            parse_vita49_dax_audio(&pkt[..pkt.len() - 4], 0x0400_000A, InputChannel::Mono)
                .is_none()
        );
    }

    #[test]
    fn vita49_reduced_bw_decodes_be_i16_mono() {
        let mut payload = Vec::new();
        for sample in [8192i16, -16384i16] {
            payload.extend_from_slice(&sample.to_be_bytes());
        }
        let pkt = build_vita49_packet(
            3,
            3,
            false,
            0x0400_0001,
            PACKET_CLASS_DAX_REDUCED_BW,
            &payload,
        );
        let decoded = parse_vita49_dax_audio(&pkt, 0x0400_0001, InputChannel::Right).unwrap();
        assert_eq!(decoded.pkt_count, 3);
        assert_eq!(decoded.samples, [0.25, -0.5]);
        assert_eq!(decoded.channel_peaks, [0.5]);
    }

    #[test]
    fn vita49_discovery_parses_flex6400_announcement() {
        let body = b"discovery_protocol_version=3.1.0.4 model=FLEX-6400 serial=1819-2541-6400-6006 version=4.2.20.41343 nickname=Mount callsign=BY5HB ip=10.20.21.11 port=4992 status=Available\0\0\0\0";
        let mut padded = body.to_vec();
        while padded.len() % 4 != 0 {
            padded.push(0);
        }
        let pkt = build_vita49_packet(
            3,
            6,
            false,
            STREAM_ID_DISCOVERY,
            PACKET_CLASS_DISCOVERY,
            &padded,
        );
        let info = parse_vita49_discovery(&pkt, "10.20.21.11".into()).unwrap();
        assert_eq!(info.model, "FLEX-6400");
        assert_eq!(info.serial, "1819-2541-6400-6006");
        assert_eq!(info.nickname, "Mount");
        assert_eq!(info.callsign, "BY5HB");
        assert_eq!(info.ip, "10.20.21.11");
        assert_eq!(info.port, 4992);
        assert_eq!(info.status, "Available");
    }

    #[test]
    fn client_and_slice_status_parsing_and_selection() {
        let ClientStatusUpdate::Connected(c1) = parse_client_status(
            "client 0x115DFCAC connected local_ptt=1 client_id=9DDCE4EE-090F-4045-BEAF-4C4A456E4075 program=SmartSDR-Win station=BY5HB-M2",
        ) else {
            panic!("expected connected client");
        };
        assert_eq!(c1.handle, "0x115DFCAC");
        assert_eq!(c1.station, "BY5HB-M2");

        let ClientStatusUpdate::Connected(c2) = parse_client_status(
            "client 0x22222222 connected client_id=AAAA-BBBB program=SmartSDR-Mac station=BY5HB-MAC",
        ) else {
            panic!("expected connected client");
        };

        let s0 = parse_slice_status(
            "slice 0 in_use=1 sample_rate=24000 RF_frequency=21.074000 client_handle=0x115DFCAC index_letter=A mode=DIGU dax=1",
        )
        .unwrap();
        assert_eq!(s0.index, 0);
        assert_eq!(s0.letter, "A");
        assert_eq!(s0.freq_mhz, "21.074000");
        assert_eq!(s0.dax, 1);

        let picked = select_target_client(&[c1.clone(), c2.clone()], &[s0.clone()], 1, None)
            .unwrap()
            .unwrap();
        assert_eq!(picked.station, "BY5HB-M2");

        assert!(select_target_client(&[c1.clone(), c2.clone()], &[s0.clone()], 2, None).is_err());

        let picked_mac =
            select_target_client(&[c1, c2], &[s0], 2, Some("by5hb-mac"))
                .unwrap()
                .unwrap();
        assert_eq!(picked_mac.station, "BY5HB-MAC");
    }

    #[test]
    fn slice_incremental_update_preserves_existing_fields() {
        let mut map = BTreeMap::new();
        let initial = apply_slice_update(
            &mut map,
            "slice 0 in_use=1 RF_frequency=21.074000 client_handle=0x115DFCAC index_letter=A mode=DIGU dax=1",
        )
        .unwrap();
        assert_eq!(initial.freq_mhz, "21.074000");

        let updated = apply_slice_update(&mut map, "slice 0 RF_frequency=14.074000").unwrap();
        assert_eq!(updated.freq_mhz, "14.074000");
        assert_eq!(updated.letter, "A");
        assert_eq!(updated.mode, "DIGU");
        assert_eq!(updated.dax, 1);
        assert_eq!(updated.client_handle, "0x115DFCAC");
        assert!(updated.in_use);

        let removed = apply_slice_update(&mut map, "slice 0 in_use=0").unwrap();
        assert!(!removed.in_use);
        assert!(map.is_empty());
    }

    fn fake_audio_pkt(pkt_count: u8, marker: f32) -> DecodedAudioPacket {
        DecodedAudioPacket {
            pkt_count,
            samples: vec![marker, marker],
            channel_peaks: vec![marker.abs()],
        }
    }

    #[test]
    fn vita_reorder_fixes_out_of_order_and_wraparound() {
        let mut buf = VitaReorderBuffer::new();
        let mut emitted = Vec::new();
        for seq in [0u8, 1, 3, 2, 4] {
            for p in buf.push(fake_audio_pkt(seq, f32::from(seq) + 1.0)) {
                emitted.push((p.pkt_count, p.samples[0]));
            }
        }
        assert_eq!(
            emitted,
            vec![(0, 1.0), (1, 2.0), (2, 3.0), (3, 4.0), (4, 5.0)]
        );

        let mut wrap = VitaReorderBuffer::new();
        let mut wrap_out = Vec::new();
        for seq in [14u8, 15, 1, 0, 2] {
            for p in wrap.push(fake_audio_pkt(seq, f32::from(seq) + 1.0)) {
                wrap_out.push((p.pkt_count, p.samples[0]));
            }
        }
        assert_eq!(
            wrap_out,
            vec![(14, 15.0), (15, 16.0), (0, 1.0), (1, 2.0), (2, 3.0)]
        );
    }

    #[test]
    fn vita_reorder_drops_duplicates_and_fills_confirmed_loss() {
        let mut dedup = VitaReorderBuffer::new();
        let mut dedup_out = Vec::new();
        for seq in [0u8, 1, 1, 2] {
            for p in dedup.push(fake_audio_pkt(seq, f32::from(seq) + 1.0)) {
                dedup_out.push((p.pkt_count, p.samples[0]));
            }
        }
        assert_eq!(dedup_out, vec![(0, 1.0), (1, 2.0), (2, 3.0)]);

        let mut loss = VitaReorderBuffer::new();
        let mut loss_out = Vec::new();
        for seq in [0u8, 1, 3, 4, 5, 6, 7, 8, 2] {
            for p in loss.push(fake_audio_pkt(seq, f32::from(seq) + 1.0)) {
                loss_out.push((p.pkt_count, p.samples[0]));
            }
        }
        assert_eq!(
            loss_out,
            vec![
                (0, 1.0),
                (1, 2.0),
                (2, 0.0),
                (3, 4.0),
                (4, 5.0),
                (5, 6.0),
                (6, 7.0),
                (7, 8.0),
                (8, 9.0),
            ]
        );
    }

    #[test]
    fn vita_reorder_resyncs_after_large_burst_gap() {
        let mut buf = VitaReorderBuffer::new();
        assert_eq!(buf.push(fake_audio_pkt(0, 1.0)).len(), 1);
        assert_eq!(buf.push(fake_audio_pkt(10, 11.0)).len(), 0);
        assert_eq!(buf.push(fake_audio_pkt(11, 12.0)).len(), 0);
        assert_eq!(buf.push(fake_audio_pkt(12, 13.0)).len(), 0);
        let resynced = buf.push(fake_audio_pkt(13, 14.0));
        assert_eq!(resynced.len(), 1);
        assert_eq!((resynced[0].pkt_count, resynced[0].samples[0]), (13, 14.0));
        assert_eq!(buf.push(fake_audio_pkt(14, 15.0)).len(), 1);
    }
}

