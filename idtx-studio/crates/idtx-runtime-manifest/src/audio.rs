//! Shared project/cooked audio envelope. Limits may only lower the native
//! implementation's bounded concurrency; they never increase frame work.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioConfig {
    pub input: bool,
    pub output: bool,
    pub microphone_purpose: String,
    /// Zero selects the implementation ceiling (4 capture, 8 playback).
    pub max_inputs: usize,
    pub max_outputs: usize,
    /// Retained buffers per behavior, zero selects 8; each is at most 256 KiB.
    pub owner_buffers: usize,
    pub minimum_media_version: u32,
}
impl Default for AudioConfig {
    fn default() -> Self { Self { input: false, output: false, microphone_purpose: String::new(),
        max_inputs: 0, max_outputs: 0, owner_buffers: 0, minimum_media_version: 1 } }
}
impl AudioConfig {
    pub fn is_empty(&self) -> bool { self == &Self::default() }
    pub fn enabled(&self) -> bool { self.input || self.output }
    pub fn validate(&self) -> Result<(), String> {
        if self.input && self.microphone_purpose.trim().is_empty() {
            return Err("audio input requires microphone_purpose for native packaging".into());
        }
        if self.microphone_purpose.len() > 1024 || self.microphone_purpose.chars().any(|c| c.is_control()) {
            return Err("microphone_purpose must be printable text, at most 1024 UTF-8 bytes".into());
        }
        if self.max_inputs > 4 || self.max_outputs > 8 || self.owner_buffers > 8 {
            return Err("audio limits exceed the native envelope (4 inputs, 8 outputs, 8 buffers per owner)".into());
        }
        if self.minimum_media_version != 1 { return Err("unsupported minimum_media_version; this SDK implements version 1".into()); }
        Ok(())
    }
    /// Check the actual selected runtime's embedded feature inventory.
    pub fn verify_runtime(&self, features: &[String]) -> Result<(), String> {
        self.validate()?;
        if self.enabled() && (!features.iter().any(|s| s == "audio") || !features.iter().any(|s| s == "media-v1")) {
            return Err("selected native runtime lacks audio/media-v1; rebuild and distribute the matching runtime".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_needs_no_microphone_and_limits_cannot_expand_the_native_envelope() {
        let mut c = AudioConfig { output: true, ..Default::default() };
        assert!(c.validate().is_ok());
        assert!(c.verify_runtime(&["audio".into(), "media-v1".into()]).is_ok());
        assert!(c.verify_runtime(&[]).is_err());
        c.input = true;
        assert!(c.validate().is_err());
        c.microphone_purpose = "Local level meter".into();
        assert!(c.validate().is_ok());
        c.max_outputs = 9;
        assert!(c.validate().is_err());
    }
}
