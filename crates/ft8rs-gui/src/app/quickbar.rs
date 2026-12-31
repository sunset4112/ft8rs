//! Top quick-control bar: FlexRadio frequency/mode lock, FT8 band buttons,
//! inline real-time VITA-49 S-meter, RX antenna, RF gain, decode profile, and
//! PSKReporter quick status.
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use ft8rs::stream::session::DecodeProfile;
use ft8rs_engine::flexcontrol::{
    control_flex_slice, query_flex_slice_state, FlexSliceControlRequest, FlexSliceControlState,
    DEFAULT_ANTENNAS, FT8_BANDS, VALID_RADIO_MODES,
};
use ft8rs_engine::flexmeter::{FlexMeterMonitor, FlexMeterSnapshot};
use ft8rs_engine::flexradio::{
    discover_flexradios_enriched, query_flexradio, FlexConnectionInfo, FlexLiveSlice,
    FlexRadioInfo, DEFAULT_FLEX_PORT,
};

use super::menu::{profile_label, MENU_PROFILES};
use super::preferences::{AudioSource, SettingsTab};
use super::Ft8rsApp;

const RADIO_TIMEOUT: Duration = Duration::from_secs(5);
const REFRESH_DEBOUNCE: Duration = Duration::from_millis(1500);

pub(super) struct FlexUiState {
    /// Always starts `false` (locked = Follow Rig) so the app never steals
    /// frequency/mode control from SmartSDR / WSJT-X / JTDX on launch.
    pub(super) freq_control_unlocked: bool,
    pub(super) connected_host: String,
    pub(super) connected_port: u16,
    pub(super) connected_dax: u8,
    pub(super) connected_station: String,
    pub(super) active_slice_id: String,
    pub(super) active_slice_letter: String,
    pub(super) dial_freq_hz: Option<u64>,
    pub(super) radio_state: Option<FlexSliceControlState>,
    pub(super) freq_input: String,
    pub(super) busy: bool,
    pub(super) status_note: Option<(bool, String)>,
    pub(super) pending_refresh_at: Option<Instant>,
    pub(super) last_meter_target: (String, u16, String),
    pub(super) meter: FlexMeterMonitor,
    pub(super) control_rx: Option<Receiver<Result<FlexSliceControlState, String>>>,
    pub(super) scan_rx: Option<Receiver<Result<Vec<FlexRadioInfo>, String>>>,
    pub(super) discovered: Vec<FlexRadioInfo>,
    pub(super) scan_error: Option<String>,
    pub(super) pskr_flush_rx: Option<Receiver<Result<usize, String>>>,
    pub(super) pskr_notice: Option<(bool, String)>,
    pub(super) initial_sync_done: bool,
}

impl FlexUiState {
    pub(super) fn new(on_meter_wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            freq_control_unlocked: false,
            connected_host: String::new(),
            connected_port: DEFAULT_FLEX_PORT,
            connected_dax: 1,
            connected_station: String::new(),
            active_slice_id: String::new(),
            active_slice_letter: String::new(),
            dial_freq_hz: None,
            radio_state: None,
            freq_input: String::new(),
            busy: false,
            status_note: None,
            pending_refresh_at: None,
            last_meter_target: (String::new(), DEFAULT_FLEX_PORT, String::new()),
            meter: FlexMeterMonitor::new(on_meter_wake),
            control_rx: None,
            scan_rx: None,
            discovered: Vec::new(),
            scan_error: None,
            pskr_flush_rx: None,
            pskr_notice: None,
            initial_sync_done: false,
        }
    }

    pub(super) fn on_flex_connected(&mut self, info: FlexConnectionInfo) {
        self.connected_host = info.host;
        self.connected_port = info.port;
        self.connected_dax = info.dax_channel;
        self.connected_station = info.station;
        if !info.slice_id.is_empty() {
            self.active_slice_id = info.slice_id;
        }
        if !info.slice_letter.is_empty() {
            self.active_slice_letter = info.slice_letter;
        }
        if let Ok(mhz) = info.freq_mhz.trim().parse::<f64>() {
            if mhz.is_finite() && mhz > 0.0 {
                self.dial_freq_hz = Some((mhz * 1_000_000.0).round() as u64);
                self.freq_input = format_mhz_compact(mhz);
            }
        }
        self.status_note = None;
        self.pending_refresh_at = Some(Instant::now() + Duration::from_millis(250));
    }

    pub(super) fn on_flex_slice_updated(&mut self, update: FlexLiveSlice) {
        if !update.slice_id.is_empty() {
            self.active_slice_id = update.slice_id.clone();
        }
        if !update.slice_letter.is_empty() {
            self.active_slice_letter = update.slice_letter.clone();
        }
        self.connected_dax = update.dax_channel;
        if let Ok(mhz) = update.freq_mhz.trim().parse::<f64>() {
            if mhz.is_finite() && mhz > 0.0 {
                self.dial_freq_hz = Some((mhz * 1_000_000.0).round() as u64);
                if let Some(st) = &mut self.radio_state {
                    st.freq_mhz = Some(mhz);
                }
            }
        }
        if !update.mode.is_empty() {
            if let Some(st) = &mut self.radio_state {
                st.mode = update.mode.to_ascii_uppercase();
            }
        }
        // Debounced full refresh (1.5s) for RX antenna / ant_list / RF gain info.
        self.pending_refresh_at = Some(Instant::now() + REFRESH_DEBOUNCE);
    }

    pub(super) fn apply_radio_state(&mut self, state: FlexSliceControlState) {
        if !state.host.is_empty() {
            self.connected_host = state.host.clone();
            self.connected_port = state.port;
        }
        if !state.station.is_empty() {
            self.connected_station = state.station.clone();
        }
        if !state.slice_id.is_empty() {
            self.active_slice_id = state.slice_id.clone();
        }
        if !state.slice_letter.is_empty() {
            self.active_slice_letter = state.slice_letter.clone();
        }
        self.connected_dax = state.dax_channel.max(1);
        if let Some(mhz) = state.freq_mhz {
            self.dial_freq_hz = Some((mhz * 1_000_000.0).round() as u64);
            self.freq_input = format_mhz_compact(mhz);
        }
        self.radio_state = Some(state);
        self.status_note = None;
    }
}

impl Default for FlexUiState {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Ft8rsApp {
    /// Resolve the active FlexRadio target `(host, port, dax_channel, station)`
    /// from the live connection or saved preferences.
    pub(super) fn effective_flex_target(&self) -> Option<(String, u16, u8, String)> {
        let host = if !self.flex_ui.connected_host.trim().is_empty() {
            self.flex_ui.connected_host.trim().to_owned()
        } else {
            self.preferences.flex_host.trim().to_owned()
        };
        if host.is_empty() {
            return None;
        }
        let port = if !self.flex_ui.connected_host.trim().is_empty() {
            self.flex_ui.connected_port
        } else {
            self.preferences
                .flex_port_parsed()
                .unwrap_or(DEFAULT_FLEX_PORT)
        };
        let dax = if !self.flex_ui.connected_host.trim().is_empty() {
            self.flex_ui.connected_dax.clamp(1, 8)
        } else {
            self.preferences.flex_dax_channel.clamp(1, 8)
        };
        let station = if !self.flex_ui.connected_station.trim().is_empty() {
            self.flex_ui.connected_station.clone()
        } else {
            self.preferences.flex_station.trim().to_owned()
        };
        Some((host, port, dax, station))
    }

    pub(super) fn sync_flex_meter_target(&mut self) {
        let desired = if let Some((host, port, _, _)) = self.effective_flex_target() {
            let slice = if self.flex_ui.active_slice_id.is_empty() {
                "0".to_owned()
            } else {
                self.flex_ui.active_slice_id.clone()
            };
            (host, port, slice)
        } else {
            (String::new(), DEFAULT_FLEX_PORT, String::new())
        };
        if desired != self.flex_ui.last_meter_target {
            self.flex_ui.last_meter_target = desired.clone();
            if desired.0.is_empty() {
                self.flex_ui.meter.clear();
            } else {
                self.flex_ui
                    .meter
                    .configure(&desired.0, desired.1, &desired.2);
            }
        }
    }

    pub(super) fn trigger_flex_refresh(&mut self, ctx: &egui::Context) {
        if self.flex_ui.busy {
            return;
        }
        let Some((host, port, dax, station)) = self.effective_flex_target() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.flex_ui.control_rx = Some(rx);
        self.flex_ui.busy = true;
        self.flex_ui.pending_refresh_at = None;
        let wake = ctx.clone();
        thread::spawn(move || {
            let res = query_flex_slice_state(&host, port, dax, &station, RADIO_TIMEOUT);
            let _ = tx.send(res);
            wake.request_repaint();
        });
    }

    pub(super) fn trigger_flex_control(
        &mut self,
        ctx: &egui::Context,
        freq_mhz: Option<f64>,
        mode: Option<String>,
        rxant: Option<String>,
        rfgain: Option<i32>,
    ) {
        if self.flex_ui.busy {
            return;
        }
        let Some((host, port, dax, station)) = self.effective_flex_target() else {
            return;
        };
        let req = FlexSliceControlRequest {
            host,
            port,
            dax_channel: dax,
            station,
            freq_mhz,
            mode,
            rxant,
            rfgain,
        };
        let (tx, rx) = mpsc::channel();
        self.flex_ui.control_rx = Some(rx);
        self.flex_ui.busy = true;
        self.flex_ui.pending_refresh_at = None;
        let wake = ctx.clone();
        thread::spawn(move || {
            let res = control_flex_slice(&req, RADIO_TIMEOUT);
            let _ = tx.send(res);
            wake.request_repaint();
        });
    }

    pub(super) fn trigger_flex_scan(&mut self, ctx: &egui::Context, host_only: bool) {
        if self.flex_ui.scan_rx.is_some() {
            return;
        }
        let configured_host = self.preferences.flex_host.trim().to_owned();
        let port = self
            .preferences
            .flex_port_parsed()
            .unwrap_or(DEFAULT_FLEX_PORT);
        let (tx, rx) = mpsc::channel();
        self.flex_ui.scan_rx = Some(rx);
        self.flex_ui.scan_error = None;
        let wake = ctx.clone();
        thread::spawn(move || {
            let res = if host_only {
                if configured_host.is_empty() {
                    Err("Enter a FlexRadio IP address first".to_owned())
                } else {
                    query_flexradio(&configured_host, port).map(|(stations, slices)| {
                        vec![FlexRadioInfo {
                            ip: configured_host,
                            port,
                            model: "FlexRadio".to_owned(),
                            serial: String::new(),
                            version: String::new(),
                            nickname: String::new(),
                            callsign: String::new(),
                            status: "Online".to_owned(),
                            stations,
                            slices,
                        }]
                    })
                }
            } else {
                match discover_flexradios_enriched(Duration::from_millis(2500)) {
                    Ok(list) if !list.is_empty() => Ok(list),
                    Ok(_) if !configured_host.is_empty() => {
                        // Fall back to direct TCP query if UDP 4992 broadcast did not reach us.
                        query_flexradio(&configured_host, port)
                            .map(|(stations, slices)| {
                                vec![FlexRadioInfo {
                                    ip: configured_host,
                                    port,
                                    model: "FlexRadio".to_owned(),
                                    serial: String::new(),
                                    version: String::new(),
                                    nickname: String::new(),
                                    callsign: String::new(),
                                    status: "Online".to_owned(),
                                    stations,
                                    slices,
                                }]
                            })
                            .or_else(|_| Ok(Vec::new()))
                    }
                    Ok(empty) => Ok(empty),
                    Err(err) if !configured_host.is_empty() => {
                        // On Windows/macOS SmartSDR may own UDP 4992; fall back to TCP query.
                        query_flexradio(&configured_host, port)
                            .map(|(stations, slices)| {
                                vec![FlexRadioInfo {
                                    ip: configured_host,
                                    port,
                                    model: "FlexRadio".to_owned(),
                                    serial: String::new(),
                                    version: String::new(),
                                    nickname: String::new(),
                                    callsign: String::new(),
                                    status: "Online".to_owned(),
                                    stations,
                                    slices,
                                }]
                            })
                            .map_err(|_| err)
                    }
                    Err(err) => Err(err),
                }
            };
            let _ = tx.send(res);
            wake.request_repaint();
        });
    }

    pub(super) fn trigger_pskr_flush(&mut self, ctx: &egui::Context) {
        if self.flex_ui.pskr_flush_rx.is_some() {
            return;
        }
        let client = Arc::clone(&self.pskr);
        let (tx, rx) = mpsc::channel();
        self.flex_ui.pskr_flush_rx = Some(rx);
        self.flex_ui.pskr_notice = None;
        let wake = ctx.clone();
        thread::spawn(move || {
            let res = client.flush_now(false);
            let _ = tx.send(res);
            wake.request_repaint();
        });
    }

    pub(super) fn pump_flex_ui(&mut self, ctx: &egui::Context) {
        // Trigger one initial passive sync if FlexRadio host is already configured.
        if !self.flex_ui.initial_sync_done {
            self.flex_ui.initial_sync_done = true;
            if self.effective_flex_target().is_some() {
                self.trigger_flex_refresh(ctx);
            }
        }

        self.sync_flex_meter_target();

        if let Some(rx) = &self.flex_ui.control_rx {
            match rx.try_recv() {
                Ok(Ok(state)) => {
                    self.flex_ui.apply_radio_state(state);
                    self.flex_ui.busy = false;
                    self.flex_ui.control_rx = None;
                    if let Some(hz) = self.flex_ui.dial_freq_hz {
                        self.pskr.set_dial_freq_hz(hz);
                    }
                    self.sync_flex_meter_target();
                }
                Ok(Err(err)) => {
                    self.flex_ui.status_note = Some((true, err));
                    self.flex_ui.busy = false;
                    self.flex_ui.control_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.flex_ui.busy = false;
                    self.flex_ui.control_rx = None;
                }
            }
        }

        if let Some(at) = self.flex_ui.pending_refresh_at {
            if Instant::now() >= at && !self.flex_ui.busy {
                self.trigger_flex_refresh(ctx);
            }
        }

        if let Some(rx) = &self.flex_ui.scan_rx {
            match rx.try_recv() {
                Ok(Ok(radios)) => {
                    self.flex_ui.discovered = radios;
                    self.flex_ui.scan_error = None;
                    self.flex_ui.scan_rx = None;
                }
                Ok(Err(err)) => {
                    self.flex_ui.scan_error = Some(err);
                    self.flex_ui.scan_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.flex_ui.scan_rx = None;
                }
            }
        }

        if let Some(rx) = &self.flex_ui.pskr_flush_rx {
            match rx.try_recv() {
                Ok(Ok(n)) => {
                    self.flex_ui.pskr_notice = Some((false, format!("+{n}")));
                    self.flex_ui.pskr_flush_rx = None;
                }
                Ok(Err(err)) => {
                    self.flex_ui.pskr_notice = Some((true, err));
                    self.flex_ui.pskr_flush_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.flex_ui.pskr_flush_rx = None;
                }
            }
        }
    }

    pub(super) fn top_quickbar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let locale = self.locale;
        let tr = |text| locale.text(text);
        let dark = ui.visuals().dark_mode;
        let has_flex = self.effective_flex_target().is_some();
        let busy = self.flex_ui.busy;
        let unlocked = self.flex_ui.freq_control_unlocked;
        let can_tune = has_flex && unlocked && !busy;
        let can_rf = has_flex && !busy;

        ui.style_mut().override_font_id = Some(egui::FontId::monospace(12.0));
        {
            let s = ui.spacing_mut();
            s.item_spacing = egui::vec2(5.0, 5.0);
            s.button_padding = egui::vec2(7.0, 3.0);
            s.interact_size.y = 22.0;
        }

        let live_freq_mhz = self
            .flex_ui
            .radio_state
            .as_ref()
            .and_then(|s| s.freq_mhz)
            .or_else(|| self.flex_ui.dial_freq_hz.map(|hz| hz as f64 / 1_000_000.0))
            .or_else(|| {
                self.current_band
                    .latest_frequency_hz()
                    .map(|hz| hz as f64 / 1_000_000.0)
            });
        let live_mode = self
            .flex_ui
            .radio_state
            .as_ref()
            .map(|s| s.mode.clone())
            .unwrap_or_default();
        let live_rxant = self
            .flex_ui
            .radio_state
            .as_ref()
            .map(|s| s.rxant.clone())
            .unwrap_or_default();
        let ant_options: Vec<String> = self
            .flex_ui
            .radio_state
            .as_ref()
            .filter(|s| !s.ant_list.is_empty())
            .map(|s| s.ant_list.clone())
            .unwrap_or_else(|| DEFAULT_ANTENNAS.iter().map(|s| (*s).to_owned()).collect());
        let live_rfgain = self.flex_ui.radio_state.as_ref().and_then(|s| s.rfgain);
        let rfgain_values: Vec<i32> = self
            .flex_ui
            .radio_state
            .as_ref()
            .map(|s| s.rfgain_info.values.clone())
            .unwrap_or_else(|| vec![-8, 0, 8, 16, 24, 32]);

        let mut tune_req: Option<(Option<f64>, Option<String>, Option<String>, Option<i32>)> = None;
        let mut profile_changed = false;
        let mut open_audio_settings = false;
        let mut refresh_clicked = false;
        let mut flush_clicked = false;

        // ── Row 1: Lock toggle + FT8 Band buttons + Inline real-time S-Meter ──
        ui.horizontal(|ui| {
            // 1) Lock toggle button (default locked: Follow Rig)
            let lock_resp = lock_toggle_button(ui, unlocked, tr, dark);
            if lock_resp.clicked() {
                self.flex_ui.freq_control_unlocked = !self.flex_ui.freq_control_unlocked;
            }
            lock_resp.on_hover_text(if unlocked {
                tr("Frequency & mode control unlocked. Click to lock back to follow-only mode.")
            } else {
                tr("Frequency & mode locked to follow SmartSDR/WSJT-X. Click to unlock tuning. RX Antenna, RF Gain, and Decode Profile remain adjustable.")
            });

            ui.label(RichText::new(tr("FT8 Band")).strong().size(11.5));

            let accent_fill = if dark {
                Color32::from_rgb(0x25, 0x63, 0xeb)
            } else {
                Color32::from_rgb(0x1d, 0x4e, 0xd8)
            };
            for b in FT8_BANDS {
                let is_active = live_freq_mhz.is_some_and(|f| (f - b.freq_mhz).abs() < 0.002);
                let label = if is_active {
                    RichText::new(b.band).strong().color(Color32::WHITE)
                } else {
                    RichText::new(b.band)
                };
                let mut btn = egui::Button::new(label);
                if is_active {
                    btn = btn.fill(accent_fill);
                }
                let resp = ui
                    .add_enabled(can_tune, btn)
                    .on_hover_text(format!("{} ({:.3} MHz DIGU)", b.band, b.freq_mhz));
                if resp.clicked() {
                    tune_req = Some((Some(b.freq_mhz), Some("DIGU".to_owned()), None, None));
                }
            }

            // Inline S-Meter occupying the remaining right half of Row 1
            // (exact position requested in the user's screenshot).
            let snap = self.flex_ui.meter.snapshot();
            ui.add_space(6.0);
            paint_inline_smeter(ui, &snap, tr, dark);
        });

        // ── Row 2: Freq + Mode + RX Ant + RF Gain + Decode Profile + Status ──
        ui.horizontal_wrapped(|ui| {
            // Custom frequency MHz + Tune
            ui.label(RichText::new(tr("Freq (MHz)")).weak().size(11.5));
            let freq_resp = ui.add_enabled(
                can_tune,
                egui::TextEdit::singleline(&mut self.flex_ui.freq_input)
                    .desired_width(74.0)
                    .hint_text("14.074"),
            );
            let submit_freq = (freq_resp.lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                || ui
                    .add_enabled(can_tune, egui::Button::new(tr("Tune")))
                    .clicked();
            if submit_freq {
                if let Ok(mhz) = self.flex_ui.freq_input.trim().parse::<f64>() {
                    tune_req = Some((Some(mhz), None, None, None));
                } else {
                    self.flex_ui.status_note = Some((true, "Invalid MHz value".to_owned()));
                }
            }

            // Radio Mode
            ui.label(RichText::new(tr("Mode")).weak().size(11.5));
            ui.add_enabled_ui(can_tune, |ui| {
                let selected_mode = if live_mode.is_empty() {
                    "--"
                } else {
                    live_mode.as_str()
                };
                egui::ComboBox::from_id_salt("qb_mode")
                    .width(64.0)
                    .selected_text(selected_mode)
                    .show_ui(ui, |ui| {
                        for m in VALID_RADIO_MODES {
                            if ui.selectable_label(live_mode == m, m).clicked() && live_mode != m {
                                tune_req = Some((None, Some(m.to_owned()), None, None));
                            }
                        }
                    });
            });

            // RX Antenna (ALWAYS enabled when FlexRadio host is available)
            ui.label(RichText::new(tr("RX antenna")).weak().size(11.5));
            ui.add_enabled_ui(can_rf, |ui| {
                let selected_ant = if live_rxant.is_empty() {
                    "--"
                } else {
                    live_rxant.as_str()
                };
                egui::ComboBox::from_id_salt("qb_rxant")
                    .width(68.0)
                    .selected_text(selected_ant)
                    .show_ui(ui, |ui| {
                        for ant in &ant_options {
                            if ui.selectable_label(live_rxant == *ant, ant).clicked()
                                && live_rxant != *ant
                            {
                                tune_req = Some((None, None, Some(ant.clone()), None));
                            }
                        }
                    });
            });

            // RF Gain - / select / + (ALWAYS enabled when FlexRadio host is available)
            ui.label(RichText::new(tr("RF Gain")).weak().size(11.5));
            let cur_idx = live_rfgain.and_then(|g| rfgain_values.iter().position(|&v| v == g));
            let can_dec = can_rf && cur_idx.is_some_and(|i| i > 0);
            let can_inc =
                can_rf && cur_idx.is_some_and(|i| i + 1 < rfgain_values.len());
            if ui.add_enabled(can_dec, egui::Button::new("-")).clicked() {
                if let Some(i) = cur_idx {
                    tune_req = Some((None, None, None, Some(rfgain_values[i - 1])));
                }
            }
            ui.add_enabled_ui(can_rf, |ui| {
                let gain_text = live_rfgain
                    .map(format_rfgain_db)
                    .unwrap_or_else(|| "--".to_owned());
                egui::ComboBox::from_id_salt("qb_rfgain")
                    .width(68.0)
                    .selected_text(gain_text)
                    .show_ui(ui, |ui| {
                        for &val in &rfgain_values {
                            let lbl = format_rfgain_db(val);
                            if ui
                                .selectable_label(live_rfgain == Some(val), &lbl)
                                .clicked()
                                && live_rfgain != Some(val)
                            {
                                tune_req = Some((None, None, None, Some(val)));
                            }
                        }
                    });
            });
            if ui.add_enabled(can_inc, egui::Button::new("+")).clicked() {
                if let Some(i) = cur_idx {
                    tune_req = Some((None, None, None, Some(rfgain_values[i + 1])));
                }
            }

            // Decode Profile + Exp. enhance (ALWAYS enabled)
            ui.label(RichText::new(tr("Profile")).weak().size(11.5));
            let before_profile = self.preferences.profile;
            egui::ComboBox::from_id_salt("qb_profile")
                .width(78.0)
                .selected_text(profile_label(self.preferences.profile))
                .show_ui(ui, |ui| {
                    for p in MENU_PROFILES {
                        ui.selectable_value(&mut self.preferences.profile, p, profile_label(p));
                    }
                });
            if self.preferences.profile != before_profile {
                profile_changed = true;
            }
            if self.preferences.profile == DecodeProfile::Hybrid {
                if ui
                    .checkbox(&mut self.preferences.hybrid_experiment, tr("Exp. enhance"))
                    .changed()
                {
                    profile_changed = true;
                }
            }

            // Compact FlexRadio live badge & PSKReporter status pill
            ui.separator();
            if has_flex {
                if ui
                    .add_enabled(!busy, egui::Button::new("Sync"))
                    .on_hover_text(tr("Refresh radio state"))
                    .clicked()
                {
                    refresh_clicked = true;
                }
                let pill_text = if let Some(st) = &self.flex_ui.radio_state {
                    let who = if st.station.is_empty() {
                        st.host.as_str()
                    } else {
                        st.station.as_str()
                    };
                    let freq = st
                        .freq_mhz
                        .map(|f| format!("{f:.3} MHz"))
                        .unwrap_or_else(|| "--".to_owned());
                    format!("{who} | {} | {freq} {}", st.slice_letter, st.mode)
                } else if !self.flex_ui.connected_host.is_empty() {
                    let slice_tag = if self.flex_ui.active_slice_letter.is_empty() {
                        String::new()
                    } else {
                        format!(" | {}", self.flex_ui.active_slice_letter)
                    };
                    format!(
                        "{}:{}{} DAX {}",
                        self.flex_ui.connected_host,
                        self.flex_ui.connected_port,
                        slice_tag,
                        self.flex_ui.connected_dax
                    )
                } else {
                    self.preferences.flex_host.clone()
                };
                let pill_color = if dark {
                    Color32::from_rgb(0x93, 0xc5, 0xfd)
                } else {
                    Color32::from_rgb(0x1d, 0x4e, 0xd8)
                };
                let pill = ui.label(RichText::new(pill_text).color(pill_color).size(11.5));
                if let Some((is_err, note)) = &self.flex_ui.status_note {
                    let col = if *is_err {
                        ui.visuals().error_fg_color
                    } else {
                        ui.visuals().weak_text_color()
                    };
                    ui.colored_label(col, RichText::new(note).size(11.0));
                } else {
                    pill.on_hover_text(format!(
                        "{} (DAX {})",
                        if self.preferences.audio_source == AudioSource::FlexRadio {
                            tr("FlexRadio Network (DAX)")
                        } else {
                            tr("FlexRadio")
                        },
                        self.flex_ui.connected_dax
                    ));
                }
            } else if ui
                .button(RichText::new(tr("Configure FlexRadio…")).size(11.5))
                .clicked()
            {
                open_audio_settings = true;
            }

            if self.preferences.pskr_enabled {
                ui.separator();
                let st = self.pskr.status();
                let psk_color = if !st.last_error.is_empty() {
                    ui.visuals().error_fg_color
                } else if dark {
                    Color32::from_rgb(0x86, 0xef, 0xac)
                } else {
                    Color32::from_rgb(0x15, 0x80, 0x3d)
                };
                let summary = format!(
                    "PSK {}/{}",
                    st.pending_count, st.uploaded_count
                );
                let hover = if st.last_error.is_empty() {
                    format!(
                        "{}: {} | {}: {} | {}: {}",
                        tr("Pending"),
                        st.pending_count,
                        tr("Uploaded"),
                        st.uploaded_count,
                        tr("Last upload"),
                        if st.last_upload_utc.is_empty() {
                            "—"
                        } else {
                            &st.last_upload_utc
                        }
                    )
                } else {
                    st.last_error.clone()
                };
                ui.label(RichText::new(summary).color(psk_color).size(11.5))
                    .on_hover_text(hover);
                let flushing = self.flex_ui.pskr_flush_rx.is_some();
                if ui
                    .add_enabled(
                        !flushing && st.pending_count > 0,
                        egui::Button::new(if flushing {
                            tr("Uploading…")
                        } else {
                            tr("Flush now")
                        }),
                    )
                    .clicked()
                {
                    flush_clicked = true;
                }
                if let Some((is_err, note)) = &self.flex_ui.pskr_notice {
                    let col = if *is_err {
                        ui.visuals().error_fg_color
                    } else {
                        psk_color
                    };
                    ui.colored_label(col, RichText::new(note).size(11.0));
                }
            }
        });

        if let Some((freq, mode, ant, gain)) = tune_req {
            self.trigger_flex_control(&ctx, freq, mode, ant, gain);
        }
        if refresh_clicked {
            self.trigger_flex_refresh(&ctx);
        }
        if profile_changed {
            self.apply_if_changed();
        }
        if open_audio_settings {
            self.select_settings_tab(SettingsTab::Audio);
            self.open_settings();
        }
        if flush_clicked {
            self.trigger_pskr_flush(&ctx);
        }
    }
}

fn format_mhz_compact(mhz: f64) -> String {
    let s = format!("{mhz:.6}");
    let trimmed = s.trim_end_matches('0');
    if let Some(whole) = trimmed.strip_suffix('.') {
        format!("{whole}.000")
    } else if let Some((_, frac)) = trimmed.split_once('.') {
        if frac.len() < 3 {
            format!("{mhz:.3}")
        } else {
            trimmed.to_owned()
        }
    } else {
        trimmed.to_owned()
    }
}

fn format_rfgain_db(val: i32) -> String {
    if val > 0 {
        format!("+{val} dB")
    } else {
        format!("{val} dB")
    }
}

/// Draw the lock toggle button with a crisp vector padlock glyph (no emoji font needed).
fn lock_toggle_button(
    ui: &mut egui::Ui,
    unlocked: bool,
    tr: impl Fn(&'static str) -> &'static str,
    dark: bool,
) -> egui::Response {
    let text = if unlocked {
        tr("Control On")
    } else {
        tr("Follow Rig")
    };
    let (bg, fg, stroke_col) = if unlocked {
        if dark {
            (
                Color32::from_rgb(0x14, 0x53, 0x2d),
                Color32::from_rgb(0x86, 0xef, 0xac),
                Color32::from_rgb(0x22, 0xc5, 0x5e),
            )
        } else {
            (
                Color32::from_rgb(0xdc, 0xfc, 0xe7),
                Color32::from_rgb(0x16, 0x65, 0x34),
                Color32::from_rgb(0x16, 0xa3, 0x4a),
            )
        }
    } else if dark {
        (
            Color32::from_rgb(0x45, 0x2a, 0x0a),
            Color32::from_rgb(0xfc, 0xd3, 0x4d),
            Color32::from_rgb(0xd9, 0x77, 0x06),
        )
    } else {
        (
            Color32::from_rgb(0xfe, 0xf3, 0xc7),
            Color32::from_rgb(0x92, 0x40, 0x0e),
            Color32::from_rgb(0xd9, 0x77, 0x06),
        )
    };

    let font = egui::FontId::monospace(11.5);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, fg);
    let icon_w = 12.0;
    let pad_x = 8.0;
    let desired = egui::vec2(icon_w + 5.0 + galley.size().x + pad_x * 2.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let fill = if resp.hovered() {
        bg.gamma_multiply(1.12)
    } else {
        bg
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        egui::CornerRadius::same(11),
        fill,
        egui::Stroke::new(1.0, stroke_col),
        egui::StrokeKind::Inside,
    );

    // Vector padlock icon on the left side of the pill.
    let cx = rect.left() + pad_x + icon_w * 0.5;
    let cy = rect.center().y;
    let body = egui::Rect::from_center_size(egui::pos2(cx, cy + 2.0), egui::vec2(8.0, 6.0));
    painter.rect_filled(body, egui::CornerRadius::same(1), fg);
    let shackle_stroke = egui::Stroke::new(1.4, fg);
    if unlocked {
        // Open shackle shifted slightly up/right.
        painter.line_segment(
            [egui::pos2(cx - 2.5, cy - 1.0), egui::pos2(cx - 2.5, cy - 4.5)],
            shackle_stroke,
        );
        painter.line_segment(
            [egui::pos2(cx - 2.5, cy - 4.5), egui::pos2(cx + 2.5, cy - 4.5)],
            shackle_stroke,
        );
        painter.line_segment(
            [egui::pos2(cx + 2.5, cy - 4.5), egui::pos2(cx + 2.5, cy - 2.8)],
            shackle_stroke,
        );
    } else {
        // Closed shackle.
        painter.line_segment(
            [egui::pos2(cx - 2.5, cy - 1.0), egui::pos2(cx - 2.5, cy - 4.2)],
            shackle_stroke,
        );
        painter.line_segment(
            [egui::pos2(cx - 2.5, cy - 4.2), egui::pos2(cx + 2.5, cy - 4.2)],
            shackle_stroke,
        );
        painter.line_segment(
            [egui::pos2(cx + 2.5, cy - 4.2), egui::pos2(cx + 2.5, cy - 1.0)],
            shackle_stroke,
        );
    }

    let text_pos = egui::pos2(
        rect.left() + pad_x + icon_w + 5.0,
        rect.center().y - galley.size().y * 0.5,
    );
    painter.galley(text_pos, galley, fg);
    resp
}

/// Draw the calibrated inline FlexRadio S-meter (S-unit badge, dBm, gradient bar
/// with S1..S9..+60 scale & 2s white peak-hold marker, and peak readout).
fn paint_inline_smeter(
    ui: &mut egui::Ui,
    snap: &FlexMeterSnapshot,
    tr: impl Fn(&'static str) -> &'static str,
    dark: bool,
) {
    let over_s9 = snap.active && snap.dbm.is_some_and(|v| v >= -73.0);
    let badge_bg = if !snap.active {
        if dark {
            Color32::from_rgb(0x27, 0x2f, 0x3f)
        } else {
            Color32::from_rgb(0xe5, 0xe7, 0xeb)
        }
    } else if over_s9 {
        if dark {
            Color32::from_rgb(0x45, 0x2a, 0x0a)
        } else {
            Color32::from_rgb(0xfe, 0xf3, 0xc7)
        }
    } else if dark {
        Color32::from_rgb(0x0c, 0x3a, 0x4a)
    } else {
        Color32::from_rgb(0xe0, 0xf2, 0xfe)
    };
    let badge_fg = if !snap.active {
        ui.visuals().weak_text_color()
    } else if over_s9 {
        if dark {
            Color32::from_rgb(0xfb, 0xbf, 0x24)
        } else {
            Color32::from_rgb(0xb4, 0x53, 0x09)
        }
    } else if dark {
        Color32::from_rgb(0x67, 0xe8, 0xf9)
    } else {
        Color32::from_rgb(0x03, 0x69, 0xa1)
    };

    ui.label(RichText::new(tr("Signal")).weak().size(11.0));

    // S-unit badge
    let badge_text = if snap.active {
        snap.s_text.as_str()
    } else {
        "--"
    };
    egui::Frame::NONE
        .fill(badge_bg)
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(badge_text).strong().color(badge_fg).size(11.5));
        });

    let dbm_text = match (snap.active, snap.dbm) {
        (true, Some(v)) => format!("{v:.1} dBm"),
        _ => "-- dBm".to_owned(),
    };
    ui.label(RichText::new(dbm_text).size(11.0));

    // Calibrated gradient S-meter bar with tick labels underneath.
    let peak_reserve = 78.0;
    let bar_w = (ui.available_width() - peak_reserve).clamp(110.0, 260.0);
    let bar_total_h = 22.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(bar_w, bar_total_h), egui::Sense::hover());
    let painter = ui.painter();

    let track_h = 8.0;
    let track_rect = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.top() + 2.0),
        egui::vec2(rect.width(), track_h),
    );
    let track_bg = if dark {
        Color32::from_rgb(0x1e, 0x29, 0x3b)
    } else {
        Color32::from_rgb(0xd1, 0xd5, 0xdb)
    };
    painter.rect_filled(track_rect, egui::CornerRadius::same(3), track_bg);

    // Segmented smooth gradient fill clipped to current S-meter percentage.
    if snap.active && snap.pct > 0.0 {
        let frac = (snap.pct / 100.0).clamp(0.0, 1.0);
        let fill_right = track_rect.left() + track_rect.width() * frac;
        let stops: [(f32, Color32); 5] = [
            (0.0, Color32::from_rgb(0x38, 0xbd, 0xf8)), // cyan S0
            (0.35, Color32::from_rgb(0x34, 0xd3, 0x99)), // emerald S5
            (0.60, Color32::from_rgb(0xfb, 0xbf, 0x24)), // amber S9
            (0.80, Color32::from_rgb(0xf9, 0x73, 0x16)), // orange +30
            (1.0, Color32::from_rgb(0xef, 0x44, 0x44)),  // red +60
        ];
        const SEGMENTS: usize = 24;
        for i in 0..SEGMENTS {
            let t0 = i as f32 / SEGMENTS as f32;
            let t1 = (i + 1) as f32 / SEGMENTS as f32;
            let x0 = track_rect.left() + track_rect.width() * t0;
            let x1 = (track_rect.left() + track_rect.width() * t1).min(fill_right);
            if x1 <= x0 {
                break;
            }
            let color = sample_gradient(&stops, 0.5 * (t0 + t1));
            let seg = egui::Rect::from_min_max(
                egui::pos2(x0, track_rect.top()),
                egui::pos2(x1, track_rect.bottom()),
            );
            painter.rect_filled(seg, egui::CornerRadius::ZERO, color);
        }
    }

    // S9 divider mark at 60%.
    let s9_x = track_rect.left() + track_rect.width() * 0.60;
    painter.vline(
        s9_x,
        track_rect.top()..=track_rect.bottom(),
        egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 110)),
    );

    // 2-second peak-hold white needle.
    if snap.active && snap.peak_pct > 0.0 {
        let px = track_rect.left() + track_rect.width() * (snap.peak_pct / 100.0).clamp(0.0, 1.0);
        let peak_col = if dark { Color32::WHITE } else { Color32::BLACK };
        painter.vline(
            px,
            (track_rect.top() - 1.0)..=(track_rect.bottom() + 1.0),
            egui::Stroke::new(2.0, peak_col),
        );
    }

    // Scale ticks underneath: S1, S3, S5, S7, S9 (60%), +20, +40, +60.
    let tick_font = egui::FontId::monospace(8.5);
    let ticks: [(f32, &str, Color32); 6] = [
        (0.067, "S1", ui.visuals().weak_text_color()),
        (0.333, "S5", ui.visuals().weak_text_color()),
        (
            0.60,
            "S9",
            if dark {
                Color32::from_rgb(0xfb, 0xbf, 0x24)
            } else {
                Color32::from_rgb(0xb4, 0x53, 0x09)
            },
        ),
        (
            0.733,
            "+20",
            if dark {
                Color32::from_rgb(0xfb, 0x92, 0x3c)
            } else {
                Color32::from_rgb(0xc2, 0x41, 0x0c)
            },
        ),
        (
            0.867,
            "+40",
            if dark {
                Color32::from_rgb(0xf8, 0x71, 0x71)
            } else {
                Color32::from_rgb(0xb9, 0x1c, 0x1c)
            },
        ),
        (
            1.0,
            "+60",
            if dark {
                Color32::from_rgb(0xef, 0x44, 0x44)
            } else {
                Color32::from_rgb(0x99, 0x1b, 0x1b)
            },
        ),
    ];
    for (frac, label, color) in ticks {
        let x = track_rect.left() + track_rect.width() * frac;
        let align = if frac <= 0.1 {
            egui::Align2::LEFT_TOP
        } else if frac >= 0.98 {
            egui::Align2::RIGHT_TOP
        } else {
            egui::Align2::CENTER_TOP
        };
        painter.text(
            egui::pos2(x, track_rect.bottom() + 1.5),
            align,
            label,
            tick_font.clone(),
            color,
        );
    }

    let peak_text = match (snap.active, snap.peak_dbm) {
        (true, Some(v)) => format!("{} {v:.1}", tr("Peak")),
        _ => format!("{} --", tr("Peak")),
    };
    ui.label(RichText::new(peak_text).weak().size(11.0));
}

fn sample_gradient(stops: &[(f32, Color32)], t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if t <= t1 {
            let f = if (t1 - t0).abs() < 1e-6 {
                0.0
            } else {
                (t - t0) / (t1 - t0)
            };
            let lerp = |a: u8, b: u8| -> u8 {
                (f32::from(a) + (f32::from(b) - f32::from(a)) * f).round() as u8
            };
            return Color32::from_rgb(lerp(c0.r(), c1.r()), lerp(c0.g(), c1.g()), lerp(c0.b(), c1.b()));
        }
    }
    stops.last().map_or(Color32::WHITE, |s| s.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flex_ui_defaults_to_locked_follow_mode_and_tracks_live_slice() {
        let mut ui_state = FlexUiState::default();
        assert!(!ui_state.freq_control_unlocked);
        assert!(ui_state.dial_freq_hz.is_none());

        ui_state.on_flex_connected(FlexConnectionInfo {
            host: "10.20.21.11".to_owned(),
            port: 4992,
            label: "FLEX-6400 'Mount'".to_owned(),
            station: "BY5HB-M2".to_owned(),
            dax_channel: 1,
            slice_id: "0".to_owned(),
            slice_letter: "A".to_owned(),
            freq_mhz: "14.074000".to_owned(),
            mode: "DIGU".to_owned(),
        });
        assert_eq!(ui_state.connected_host, "10.20.21.11");
        assert_eq!(ui_state.dial_freq_hz, Some(14_074_000));
        assert_eq!(ui_state.freq_input, "14.074");
        assert!(!ui_state.freq_control_unlocked);

        ui_state.on_flex_slice_updated(FlexLiveSlice {
            slice_id: "0".to_owned(),
            slice_letter: "A".to_owned(),
            freq_mhz: "21.074000".to_owned(),
            mode: "DIGU".to_owned(),
            dax_channel: 1,
        });
        assert_eq!(ui_state.dial_freq_hz, Some(21_074_000));
        assert!(ui_state.pending_refresh_at.is_some());
    }

    #[test]
    fn compact_freq_and_rfgain_formatting() {
        assert_eq!(format_mhz_compact(14.074), "14.074");
        assert_eq!(format_mhz_compact(18.1), "18.100");
        assert_eq!(format_mhz_compact(7.0745), "7.0745");
        assert_eq!(format_rfgain_db(-8), "-8 dB");
        assert_eq!(format_rfgain_db(0), "0 dB");
        assert_eq!(format_rfgain_db(24), "+24 dB");
    }
}
