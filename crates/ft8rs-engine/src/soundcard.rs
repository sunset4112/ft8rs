//! Live audio capture, slot timing, and blocking soundcard decode APIs.

use std::time::Duration;

mod capture;
mod monitor;
mod slots;

pub use capture::{
    list_soundcards, migrate_device_name, InputChannel, SoundcardDeviceInfo, SoundcardFormatInfo,
};
pub use monitor::{
    decode_soundcard_streaming_decodes, decode_soundcard_streaming_tagged, SoundcardDecodeOptions,
};

#[cfg(test)]
pub(crate) use capture::failed_capture;
pub(crate) use capture::{
    capture_now_ms, new_audio_inbox, record_dropped_block, set_capture_error,
    start_input_stream, AudioCapture, AudioChunk, CaptureHealth, CaptureRecvError,
};
pub(crate) use monitor::decode_capture_streaming_tagged;
pub(crate) use slots::{peak_level, PeriodAccumulator, SlotStage};

pub(crate) const CAPTURE_TIMEOUT: Duration = Duration::from_secs(slots::SLOT_SECONDS + 8);
