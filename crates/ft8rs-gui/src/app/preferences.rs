//! Persisted preferences and validation before submitting engine state.
use ft8rs::stream::session::{DecodeProfile, StreamDecodeConfig};
use ft8rs_engine::flexradio::{FlexInputConfig, DEFAULT_FLEX_PORT};
use ft8rs_engine::pskreporter::{
    PskReporterConfig, DEFAULT_PSKR_HOST, DEFAULT_PSKR_INTERVAL_SEC, DEFAULT_PSKR_PORT,
};
use ft8rs_engine::reconfig::EngineState;
use ft8rs_engine::report::UdpConfig;
use ft8rs_engine::soundcard::{InputChannel, SoundcardDeviceInfo};

use super::decode_log::DisplayFilters;
use super::norm;
use crate::i18n::Language;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum SettingsTab {
    General,
    Audio,
    Decode,
    Frequency,
    Output,
    Compare,
    Advanced,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum AudioSource {
    #[default]
    Soundcard,
    FlexRadio,
}

impl AudioSource {
    pub(super) fn parse(value: &str) -> Self {
        match value.trim() {
            "flexradio" => Self::FlexRadio,
            _ => Self::Soundcard,
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Soundcard => "soundcard",
            Self::FlexRadio => "flexradio",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FlexMode {
    #[default]
    MultiFlex,
    Standalone,
}

impl FlexMode {
    pub(super) fn parse(value: &str) -> Self {
        match value.trim() {
            "standalone" => Self::Standalone,
            _ => Self::MultiFlex,
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::MultiFlex => "multiflex",
            Self::Standalone => "standalone",
        }
    }
}

pub(super) struct Preferences {
    pub(super) mycall: String,
    pub(super) hiscall: String,
    pub(super) hisgrid: String,
    pub(super) nfqso: String,
    pub(super) language: Language,
    pub(super) profile: DecodeProfile,
    pub(super) swl: bool,
    pub(super) hybrid_experiment: bool,
    pub(super) nfa: String,
    pub(super) nfb: String,
    pub(super) mygrid: String,
    pub(super) udp_on: bool,
    pub(super) udp_host: String,
    pub(super) udp_port: String,
    pub(super) hide_hash: bool,
    pub(super) show_country: bool,
    pub(super) display_filters: DisplayFilters,
    pub(super) udp_in_on: bool,
    pub(super) udp_in_host: String,
    pub(super) udp_in_port: String,
    pub(super) udp_in_tol: f64,
    pub(super) selected_device: Option<String>,
    pub(super) input_channel: InputChannel,

    // FlexRadio direct network DAX audio & control.
    pub(super) audio_source: AudioSource,
    pub(super) flex_mode: FlexMode,
    pub(super) flex_host: String,
    pub(super) flex_port: String,
    pub(super) flex_dax_channel: u8,
    pub(super) flex_station: String,
    pub(super) flex_freq_mhz: String,
    pub(super) flex_ant: String,

    // PSKReporter IPFIX spot upload.
    pub(super) pskr_enabled: bool,
    pub(super) pskr_callsign: String,
    pub(super) pskr_locator: String,
    pub(super) pskr_antenna: String,
    pub(super) pskr_host: String,
    pub(super) pskr_port: String,
    pub(super) pskr_interval_sec: String,
    pub(super) pskr_fallback_freq_mhz: String,
}

impl Preferences {
    pub(super) fn load(storage: Option<&dyn eframe::Storage>) -> Self {
        // Restore IDs; legacy names migrate after enumeration only if unique.
        // Missing or ambiguous selections are reported instead of falling back.
        let load = |key: &str, default: &str| -> String {
            storage
                .and_then(|st| st.get_string(key))
                .unwrap_or_else(|| default.to_string())
        };
        let load_bool = |key: &str, default: bool| -> bool {
            storage
                .and_then(|st| st.get_string(key))
                .map(|value| value == "1")
                .unwrap_or(default)
        };
        let language = Language::parse(&load("language", "auto"));
        let device = load("device", "");
        let profile =
            DecodeProfile::parse(&load("profile", "wsjtx")).unwrap_or(DecodeProfile::Wsjtx);
        let mycall = load("mycall", "");
        let flex_dax_channel = load("flex_dax_channel", "1")
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|ch| (1..=8).contains(ch))
            .unwrap_or(1);

        Self {
            language,
            mycall,
            hiscall: load("hiscall", ""),
            hisgrid: load("hisgrid", ""),
            nfqso: load("nfqso", "0"),
            profile,
            swl: load_bool("swl", false),
            hybrid_experiment: load_bool("hybrid_experiment", false),
            nfa: load("nfa", "200"),
            nfb: load("nfb", "3000"),
            mygrid: load("mygrid", ""),
            udp_on: load_bool("udp_on", false),
            udp_host: load("udp_host", "127.0.0.1"),
            udp_port: load("udp_port", "2238"),
            hide_hash: load_bool("hide_hash", false),
            show_country: load_bool("show_country", true),
            display_filters: DisplayFilters {
                hide_contest: load_bool("hide_contest", true),
                hide_telemetry: load_bool("hide_telemetry", true),
            },
            udp_in_on: load_bool("udp_in_on", true),
            udp_in_host: load("udp_in_host", "127.0.0.1"),
            udp_in_port: load("udp_in_port", "2237"),
            udp_in_tol: load("udp_in_tol", "7").trim().parse().unwrap_or(7.0),
            selected_device: (!device.is_empty()).then_some(device),
            // Preserve the operator's channel choice; Mono negotiates a native
            // mono stream and otherwise takes the first capture channel.
            input_channel: InputChannel::parse(&load("audio_channel", "mono")).unwrap_or_default(),
            audio_source: AudioSource::parse(&load("audio_source", "soundcard")),
            flex_mode: FlexMode::parse(&load("flex_mode", "multiflex")),
            flex_host: load("flex_host", ""),
            flex_port: load("flex_port", &DEFAULT_FLEX_PORT.to_string()),
            flex_dax_channel,
            flex_station: load("flex_station", ""),
            flex_freq_mhz: load("flex_freq_mhz", "14.074"),
            flex_ant: load("flex_ant", "ANT1"),
            pskr_enabled: load_bool("pskr_enabled", false),
            pskr_callsign: load("pskr_callsign", ""),
            pskr_locator: load("pskr_locator", ""),
            pskr_antenna: load("pskr_antenna", ""),
            pskr_host: load("pskr_host", DEFAULT_PSKR_HOST),
            pskr_port: load("pskr_port", &DEFAULT_PSKR_PORT.to_string()),
            pskr_interval_sec: load("pskr_interval_sec", &DEFAULT_PSKR_INTERVAL_SEC.to_string()),
            pskr_fallback_freq_mhz: load("pskr_fallback_freq_mhz", ""),
        }
    }

    pub(super) fn save(&self, storage: &mut dyn eframe::Storage) {
        let bs = |value: bool| if value { "1" } else { "0" }.to_string();
        storage.set_string("language", self.language.as_str().to_owned());
        storage.set_string("mycall", self.mycall.clone());
        storage.set_string("hiscall", self.hiscall.clone());
        storage.set_string("hisgrid", self.hisgrid.clone());
        storage.set_string("nfqso", self.nfqso.clone());
        storage.set_string("mygrid", self.mygrid.clone());
        storage.set_string("profile", self.profile.as_str().to_string());
        storage.set_string("swl", bs(self.swl));
        storage.set_string("hybrid_experiment", bs(self.hybrid_experiment));
        storage.set_string("nfa", self.nfa.clone());
        storage.set_string("nfb", self.nfb.clone());
        storage.set_string("udp_on", bs(self.udp_on));
        storage.set_string("udp_host", self.udp_host.clone());
        storage.set_string("udp_port", self.udp_port.clone());
        storage.set_string("hide_hash", bs(self.hide_hash));
        storage.set_string("show_country", bs(self.show_country));
        storage.set_string("hide_contest", bs(self.display_filters.hide_contest));
        storage.set_string("hide_telemetry", bs(self.display_filters.hide_telemetry));
        storage.set_string("udp_in_on", bs(self.udp_in_on));
        storage.set_string("udp_in_host", self.udp_in_host.clone());
        storage.set_string("udp_in_port", self.udp_in_port.clone());
        storage.set_string("udp_in_tol", self.udp_in_tol.to_string());
        storage.set_string("device", self.selected_device.clone().unwrap_or_default());
        storage.set_string("audio_channel", self.input_channel.as_str().to_string());
        storage.set_string("audio_source", self.audio_source.as_str().to_owned());
        storage.set_string("flex_mode", self.flex_mode.as_str().to_owned());
        storage.set_string("flex_host", self.flex_host.clone());
        storage.set_string("flex_port", self.flex_port.clone());
        storage.set_string("flex_dax_channel", self.flex_dax_channel.to_string());
        storage.set_string("flex_station", self.flex_station.clone());
        storage.set_string("flex_freq_mhz", self.flex_freq_mhz.clone());
        storage.set_string("flex_ant", self.flex_ant.clone());
        storage.set_string("pskr_enabled", bs(self.pskr_enabled));
        storage.set_string("pskr_callsign", self.pskr_callsign.clone());
        storage.set_string("pskr_locator", self.pskr_locator.clone());
        storage.set_string("pskr_antenna", self.pskr_antenna.clone());
        storage.set_string("pskr_host", self.pskr_host.clone());
        storage.set_string("pskr_port", self.pskr_port.clone());
        storage.set_string("pskr_interval_sec", self.pskr_interval_sec.clone());
        storage.set_string(
            "pskr_fallback_freq_mhz",
            self.pskr_fallback_freq_mhz.clone(),
        );
    }

    pub(super) fn build_state(
        &self,
        devices: &[SoundcardDeviceInfo],
    ) -> Result<EngineState, String> {
        let mut config = StreamDecodeConfig {
            profile: self.profile,
            mycall: norm(&self.mycall),
            mygrid: norm(&self.mygrid),
            hiscall: norm(&self.hiscall),
            hisgrid: norm(&self.hisgrid),
            swl: self.swl,
            hybrid_experiment: self.hybrid_experiment,
            nagain: false,
            filter: false,
            hide_dupes: false,
            hide_hash: self.hide_hash,
            ..StreamDecodeConfig::default()
        };
        (config.nfa, config.nfb) = parse_frequency_range(&self.nfa, &self.nfb)?;
        let nfqso = self
            .nfqso
            .trim()
            .parse::<f64>()
            .map_err(|_| "RX frequency must be a number".to_owned())?;
        config.nfqso =
            ft8rs::stream::validation::normalize_rx_frequency(nfqso, config.nfa, config.nfb)?;

        let (device, flex) = match self.audio_source {
            AudioSource::Soundcard => (
                self.selected_device
                    .as_deref()
                    .map(|selector| {
                        let migrated =
                            ft8rs_engine::soundcard::migrate_device_name(selector, devices)?;
                        if !migrated.starts_with("id:") {
                            return Err(format!(
                                "Saved input '{selector}' is unavailable; select an input device"
                            ));
                        }
                        Ok(migrated)
                    })
                    .transpose()?,
                None,
            ),
            AudioSource::FlexRadio => (None, Some(self.flex_config()?)),
        };

        Ok(EngineState {
            device,
            channel: self.input_channel,
            flex,
            config,
            udp: self.udp_config()?,
        })
    }

    pub(super) fn flex_port_parsed(&self) -> Result<u16, String> {
        self.flex_port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|&port| port != 0)
            .ok_or_else(|| "FlexRadio port must be an integer from 1 to 65535".to_owned())
    }

    fn flex_config(&self) -> Result<FlexInputConfig, String> {
        let port = self.flex_port_parsed()?;
        if !(1..=8).contains(&self.flex_dax_channel) {
            return Err("DAX channel must be between 1 and 8".to_owned());
        }
        let host = {
            let trimmed = self.flex_host.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        };
        let (station, freq_mhz, ant) = match self.flex_mode {
            FlexMode::MultiFlex => {
                let st = self.flex_station.trim();
                (
                    (!st.is_empty()).then(|| st.to_owned()),
                    None,
                    "ANT1".to_owned(),
                )
            }
            FlexMode::Standalone => {
                let freq = self
                    .flex_freq_mhz
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite() && (0.03..=60.0).contains(f))
                    .ok_or_else(|| {
                        "Standalone frequency must be between 0.03 and 60.0 MHz".to_owned()
                    })?;
                let ant = self.flex_ant.trim().to_ascii_uppercase();
                if ant.is_empty() {
                    return Err("Standalone RX antenna is required".to_owned());
                }
                (None, Some(freq), ant)
            }
        };
        Ok(FlexInputConfig {
            host,
            port,
            dax_channel: self.flex_dax_channel,
            station,
            freq_mhz,
            ant,
            udp_bind: "0.0.0.0:0".to_owned(),
        })
    }

    fn udp_config(&self) -> Result<Option<UdpConfig>, String> {
        if !self.udp_on {
            return Ok(None);
        }
        if self.udp_host.trim().is_empty() {
            return Err("UDP report host is required".to_string());
        }
        Ok(Some(UdpConfig {
            host: self.udp_host.trim().to_string(),
            port: parse_port(&self.udp_port)?,
        }))
    }

    pub(super) fn pskr_config(&self) -> Result<PskReporterConfig, String> {
        let callsign = if !self.pskr_callsign.trim().is_empty() {
            self.pskr_callsign.trim().to_ascii_uppercase()
        } else {
            self.mycall.trim().to_ascii_uppercase()
        };
        let locator = if !self.pskr_locator.trim().is_empty() {
            self.pskr_locator.trim().to_ascii_uppercase()
        } else {
            self.mygrid.trim().to_ascii_uppercase()
        };
        let host = self.pskr_host.trim().to_owned();
        let port = self
            .pskr_port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|&p| p != 0)
            .ok_or_else(|| "PSKReporter port must be an integer from 1 to 65535".to_owned())?;
        let interval_sec = self
            .pskr_interval_sec
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&s| (60..=1800).contains(&s))
            .ok_or_else(|| {
                "PSKReporter upload interval must be between 60 and 1800 seconds".to_owned()
            })?;

        if !self.pskr_fallback_freq_mhz.trim().is_empty() {
            let valid = self
                .pskr_fallback_freq_mhz
                .trim()
                .parse::<f64>()
                .ok()
                .is_some_and(|v| v.is_finite() && (0.03..=3000.0).contains(&v));
            if !valid {
                return Err("Fallback dial frequency must be a valid MHz number".to_owned());
            }
        }

        if self.pskr_enabled {
            if callsign.is_empty() {
                return Err("PSKReporter requires a receiver callsign".to_owned());
            }
            if locator.is_empty() {
                return Err("PSKReporter requires a receiver grid locator".to_owned());
            }
            if host.is_empty() {
                return Err("PSKReporter host is required".to_owned());
            }
        }

        Ok(PskReporterConfig {
            enabled: self.pskr_enabled,
            callsign,
            locator,
            antenna: self.pskr_antenna.trim().to_owned(),
            host: if host.is_empty() {
                DEFAULT_PSKR_HOST.to_owned()
            } else {
                host
            },
            port,
            interval_sec,
        })
    }

    pub(super) fn pskr_fallback_dial_hz(&self) -> Option<u64> {
        self.pskr_fallback_freq_mhz
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|mhz| (mhz * 1_000_000.0).round() as u64)
    }

    pub(super) fn settings_validation_error(&self, tab: SettingsTab) -> Option<String> {
        match tab {
            SettingsTab::Audio if self.audio_source == AudioSource::FlexRadio => {
                self.flex_config().err()
            }
            SettingsTab::Frequency => parse_frequency_range(&self.nfa, &self.nfb).err(),
            SettingsTab::Output => {
                if let Err(err) = self.udp_config() {
                    return Some(err);
                }
                if self.pskr_enabled {
                    return self.pskr_config().err();
                }
                None
            }
            SettingsTab::Compare if self.udp_in_on => {
                if self.udp_in_host.trim().is_empty() {
                    Some("UDP listen host is required".to_owned())
                } else {
                    parse_port(&self.udp_in_port).err()
                }
            }
            _ => None,
        }
    }

    pub(super) fn invalid_monitor_settings_page(&self) -> Option<SettingsTab> {
        [SettingsTab::Audio, SettingsTab::Frequency, SettingsTab::Output]
            .into_iter()
            .find(|&tab| self.settings_validation_error(tab).is_some())
    }
}

fn parse_frequency_range(low: &str, high: &str) -> Result<(f64, f64), String> {
    let parse = |value: &str| {
        value
            .trim()
            .parse::<f64>()
            .map_err(|_| "Frequency range must contain numbers".to_owned())
    };
    let (low, high) = (parse(low)?, parse(high)?);
    ft8rs::stream::validation::validate_frequency_range(low, high)?;
    Ok((low, high))
}

pub(super) fn parse_port(value: &str) -> Result<u16, String> {
    value
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|&port| port != 0)
        .ok_or_else(|| "UDP port must be an integer from 1 to 65535".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_numeric_settings_without_silent_defaults() {
        assert_eq!(parse_frequency_range("200", "3000"), Ok((200.0, 3000.0)));
        for (low, high) in [
            ("NaN", "3000"),
            ("200", "inf"),
            ("bad", "3000"),
            ("3000", "200"),
            ("200", "200"),
            ("-1", "3000"),
            ("200", "5001"),
        ] {
            assert!(parse_frequency_range(low, high).is_err());
        }
        assert_eq!(parse_port(" 2237 "), Ok(2237));
        for value in ["", "0", "65536", "-1", "abc"] {
            assert!(parse_port(value).is_err());
        }
    }

    #[test]
    fn flex_and_pskr_preferences_validate_and_build_state() {
        let mut prefs = Preferences::load(None);
        prefs.audio_source = AudioSource::FlexRadio;
        prefs.flex_host = "10.20.21.11".to_owned();
        prefs.flex_dax_channel = 1;
        let state = prefs.build_state(&[]).unwrap();
        assert!(state.device.is_none());
        let flex = state.flex.expect("flex config");
        assert_eq!(flex.host.as_deref(), Some("10.20.21.11"));
        assert_eq!(flex.dax_channel, 1);

        prefs.pskr_enabled = true;
        assert!(prefs.pskr_config().is_err());
        prefs.mycall = "BY5HB".to_owned();
        prefs.mygrid = "OL78".to_owned();
        let pskr = prefs.pskr_config().unwrap();
        assert_eq!(pskr.callsign, "BY5HB");
        assert_eq!(pskr.locator, "OL78");
    }
}
