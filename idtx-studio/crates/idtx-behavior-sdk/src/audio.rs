//! Continuous, user-relative PCM capture/playback. Input and output have separate
//! grants; local audio requires no network. Opens are asynchronous: poll status
//! or implement a small `on_audio` control hook. Run sustained PCM processing in
//! the isolated `on_media` instance, started with `Processing::start`.
//!
//! `AudioBuffer::range` owns one ByteBuffer reference. Release it explicitly.
//! Stop discards queued data; finish drains through the device's reported
//! playback timestamp. Interruption is terminal: resume/reopen is explicit.

use crate::{media_imports as ffi, result::Result};
pub use crate::abi::media::{AudioBuffer, AudioDeviceInfo, AudioDevicesStatus, AudioFormat, AudioStreamConfig, AudioStreamStatus};
use crate::abi::media::*;

pub struct AudioDevices;
impl AudioDevices {
    pub fn status() -> Result<AudioDevicesStatus> {
        let mut out = AudioDevicesStatus::default();
        ffi::check(unsafe { ffi::idtx_audio_devices(&mut out) })?; Ok(out)
    }
    pub fn get(index: u32) -> Result<AudioDeviceInfo> {
        let mut out = AudioDeviceInfo::default();
        ffi::check(unsafe { ffi::idtx_audio_device(index, &mut out) })?; Ok(out)
    }
    pub fn refresh() -> Result<()> { ffi::check(unsafe { ffi::idtx_audio_refresh() }) }
    pub fn request_microphone_permission() -> Result<()> { ffi::check(unsafe { ffi::idtx_audio_permission_request() }) }
    pub fn clock_ns() -> Result<u64> {
        let mut time = 0; ffi::check(unsafe { ffi::idtx_media_clock(&mut time) })?; Ok(time)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioInput(pub u64);
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioOutput(pub u64);

macro_rules! stream {
    ($ty:ident, $open:ident) => {
        impl $ty {
            pub fn open(config: AudioStreamConfig) -> Result<Self> {
                let mut id = 0; ffi::check(unsafe { ffi::$open(&config, &mut id) })?; Ok(Self(id))
            }
            pub fn status(self) -> Result<AudioStreamStatus> {
                let mut out = AudioStreamStatus::default();
                ffi::check(unsafe { ffi::idtx_audio_status(self.0, &mut out) })?; Ok(out)
            }
            pub fn mute(self, muted: bool) -> Result<()> { self.control(CONTROL_MUTE, if muted { 1.0 } else { 0.0 }) }
            pub fn flush(self) -> Result<()> { self.control(CONTROL_FLUSH, 0.0) }
            pub fn stop(self) -> Result<()> { self.control(CONTROL_STOP, 0.0) }
            pub fn close(self) -> Result<()> { self.control(CONTROL_CLOSE, 0.0) }
            fn control(self, op: u32, value: f32) -> Result<()> { ffi::check(unsafe { ffi::idtx_audio_control(self.0, op, value) }) }
        }
    };
}
stream!(AudioInput, idtx_audio_input_open);
stream!(AudioOutput, idtx_audio_output_open);
impl AudioInput {
    /// Returns a small-batch sealed host buffer without copying PCM through the
    /// frame-owned WASM store. WouldBlock means no complete batch is available.
    pub fn read(self) -> Result<AudioBuffer> {
        let mut out = AudioBuffer::default();
        ffi::check(unsafe { ffi::idtx_audio_capture(self.0, &mut out) })?; Ok(out)
    }
}
impl AudioOutput {
    /// Whole-range acceptance or WouldBlock; bytes must match the stream's
    /// declared interleaved PCM format and frame alignment.
    pub fn enqueue(self, range: BufferRange) -> Result<()> { ffi::check(unsafe { ffi::idtx_audio_enqueue(self.0, &range) }) }
    pub fn gain(self, gain: f32) -> Result<()> { self.control(CONTROL_GAIN, gain) }
    pub fn finish(self) -> Result<()> { self.control(CONTROL_FINISH, 0.0) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_stubs_never_claim_hardware_success() {
        assert_eq!(AudioInput::open(AudioStreamConfig::default()).unwrap_err().code(), crate::abi::ErrorCode::Unsupported);
        assert_eq!(AudioDevices::request_microphone_permission().unwrap_err().code(), crate::abi::ErrorCode::Unsupported);
    }
}
