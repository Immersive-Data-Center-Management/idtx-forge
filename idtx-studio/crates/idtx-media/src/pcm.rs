//! Worker-only PCM conversion. Linear interpolation retains phase across chunks;
//! no packet-local rate rounding (44.1 kHz and unequal duplex clocks are valid).
use crate::abi::*;

pub fn decode(bytes: &[u8], format: AudioFormat) -> [f32; 2] {
    let sample = |channel: usize| {
        let n = if format.representation == PCM_I16 { 2 } else { 4 };
        let offset = channel * n;
        let value = if n == 2 {
            f32::from(i16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())) / 32768.0
        } else { f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) };
        if value.is_finite() { value.clamp(-1.0, 1.0) } else { 0.0 }
    };
    let left = sample(0);
    [left, if format.channels == 2 { sample(1) } else { left }]
}

pub fn encode(frame: [f32; 2], format: AudioFormat, bytes: &mut [u8]) {
    let n = if format.representation == PCM_I16 { 2 } else { 4 };
    for c in 0..format.channels as usize {
        let value = if format.channels == 1 { (frame[0] + frame[1]) * 0.5 } else { frame[c] };
        let value = if value.is_finite() { value.clamp(-1.0, 1.0) } else { 0.0 };
        if n == 2 {
            let sample = (value * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            bytes[c * n..c * n + n].copy_from_slice(&sample.to_le_bytes());
        } else { bytes[c * n..c * n + n].copy_from_slice(&value.to_le_bytes()); }
    }
}

pub struct Resampler {
    previous: [f32; 2],
    index: u64,
    next: f64,
    step: f64,
}
impl Resampler {
    pub fn new(source_rate: u32, destination_rate: u32) -> Self {
        Self { previous: [0.0; 2], index: 0, next: 0.0,
            step: f64::from(source_rate) / f64::from(destination_rate) }
    }
    pub fn push(&mut self, frame: [f32; 2], mut emit: impl FnMut([f32; 2])) {
        if self.index == 0 { self.previous = frame; }
        // Rates are validated to [8k,96k], so this loop emits at most 13 frames.
        for _ in 0..13 {
            if self.next > self.index as f64 { break; }
            let t = (self.next - self.index.saturating_sub(1) as f64).clamp(0.0, 1.0) as f32;
            emit([self.previous[0] + (frame[0] - self.previous[0]) * t,
                  self.previous[1] + (frame[1] - self.previous[1]) * t]);
            self.next += self.step;
        }
        self.previous = frame;
        self.index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conversion_preserves_duration_pitch_and_channels_across_chunks() {
        for source in [16_000, 22_050, 44_100, 48_000] {
            for destination in [16_000, 44_100, 48_000] {
                let mut converter = Resampler::new(source, destination);
                let mut count = 0;
                let mut crossings = 0;
                let mut last = 0.0;
                for i in 0..source {
                    let phase = i as f32 * 2.0 * std::f32::consts::PI * 400.0 / source as f32;
                    converter.push([phase.sin(), -phase.sin()], |frame| {
                        assert!((frame[0] + frame[1]).abs() < 1e-6);
                        if last < 0.0 && frame[0] >= 0.0 { crossings += 1; }
                        last = frame[0]; count += 1;
                    });
                }
                assert!((count as i64 - i64::from(destination)).abs() <= 6);
                assert!((crossings as i32 - 400).abs() <= 1);
            }
        }
        let format = AudioFormat { representation: PCM_I16, ..AudioFormat::STEREO_48K };
        let mut bytes = [0; 4];
        encode([-1.0, 0.5], format, &mut bytes);
        assert_eq!(decode(&bytes, format), [-1.0, 0.5]);
    }
}
