//! ft8rs live runtime.
//!
//! Owns the real-time audio path (cpal soundcard capture) and the shared output
//! sinks (UDP decode reports), built on top of the UI-independent `ft8rs` core.
//! Offline WAV decoding stays in the core crate; this crate is for live monitor.

pub mod dxcc;
pub mod engine;
mod events;
pub mod flexcontrol;
pub mod flexmeter;
pub mod flexradio;
pub mod protocol;
pub mod pskreporter;
pub mod reconfig;
pub mod report;
pub mod soundcard;
mod worker;

pub use worker::run_decode_worker_if_requested;

pub use engine::EngineHandle;

pub use soundcard::{
    decode_soundcard_streaming_decodes, decode_soundcard_streaming_tagged, list_soundcards,
    InputChannel, SoundcardDecodeOptions, SoundcardDeviceInfo, SoundcardFormatInfo,
};

pub use flexradio::{
    decode_flexradio_streaming_tagged, discover_flexradios, discover_flexradios_enriched,
    query_flexradio, FlexClientInfo, FlexConnectionInfo, FlexDecodeOptions, FlexInputConfig,
    FlexLiveSlice, FlexRadioInfo, FlexSliceInfo, DEFAULT_FLEX_PORT,
};
