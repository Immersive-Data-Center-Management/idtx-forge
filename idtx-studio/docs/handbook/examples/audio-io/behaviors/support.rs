use idtx_behavior_sdk::{prelude::*, abi::media::*, buffer::BufferRange, arrayvec::ArrayVec};

#[derive(Default)]
pub struct Releases(ArrayVec<ByteBuffer, 8>);
impl Releases {
    pub fn release(&mut self, buffer: ByteBuffer) {
        if let Err(error) = buffer.release() {
            if error.code() == ErrorCode::WouldBlock && !self.0.contains(&buffer) {
                // There can be at most eight owned buffer slots, so this list
                // cannot grow with recording duration or network latency.
                let _ = self.0.try_push(buffer);
            }
        }
    }
    pub fn retry(&mut self) {
        for i in (0..self.0.len()).rev() {
            if self.0[i].release().is_ok() { self.0.swap_remove(i); }
        }
    }
}

/// Generate one repeating triangle-wave block on the isolated worker. Retain
/// this sealed buffer and reuse its range; playback queues retain independently.
pub fn tone(format: AudioFormat, frames: usize, period: usize, releases: &mut Releases) -> Result<BufferRange> {
    let mut bytes = [0u8; 4096];
    let sample_bytes = format.frame_bytes();
    for i in 0..frames {
        let phase = (i % period) as f32 / period as f32;
        let value = (1.0 - 4.0 * (phase - 0.5).abs()) * 0.08;
        if format.representation == PCM_F32 { bytes[i * sample_bytes..i * sample_bytes + 4].copy_from_slice(&value.to_le_bytes()); }
        else { bytes[i * sample_bytes..i * sample_bytes + 2].copy_from_slice(&((value * 32767.0) as i16).to_le_bytes()); }
    }
    let buffer = ByteBuffer::create(frames * sample_bytes)?;
    if let Err(error) = buffer.write(0, &bytes[..frames * sample_bytes]).and_then(|()| buffer.seal()) {
        releases.release(buffer); return Err(error);
    }
    Ok(buffer.range(0, (frames * sample_bytes) as u32))
}

pub fn fill(output: AudioOutput, range: BufferRange) {
    // Fixed work per processing turn, not "drain until empty". Queue 20 ms ahead.
    for _ in 0..2 {
        let Ok(status) = output.status() else { break };
        if status.state != RUNNING || status.queued_frames >= status.format.sample_rate / 50 { break; }
        if output.enqueue(range).is_err() { break; }
    }
}

#[derive(Deserialize)]
#[serde(crate = "idtx_behavior_sdk::serde")]
pub struct Config {
    pub enabled: bool,
    #[serde(default)]
    pub relay: ContextString<256>,
}
pub fn config(ctx: &Ctx) -> Result<Config> { ctx.context(&mut [0; 512]) }
