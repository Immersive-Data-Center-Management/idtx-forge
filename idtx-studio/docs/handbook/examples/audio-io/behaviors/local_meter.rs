use idtx_behavior_sdk::{prelude::*, abi::media::*};
#[path = "support.rs"]
mod support;

#[derive(Default)]
pub struct LocalMeter {
    input: Option<AudioInput>,
    peak: f32,
    turns: u32,
    releases: support::Releases,
}

#[behavior(kind = "runtime")]
impl LocalMeter {
    fn on_start(&mut self, ctx: &Ctx) -> Result<()> {
        if support::config(ctx)?.enabled {
            AudioDevices::request_microphone_permission()?;
            Processing::start()?;
        }
        Ok(())
    }
    fn on_media(&mut self, _ctx: &Ctx) -> Result<()> {
        self.releases.retry();
        let devices = AudioDevices::status()?;
        if !matches!(devices.permission, PERMISSION_GRANTED | PERMISSION_SYSTEM_CONTROLLED) { return Ok(()); }
        if self.input.is_none() {
            self.input = AudioInput::open(AudioStreamConfig { format: AudioFormat { sample_rate: 16_000, ..AudioFormat::MONO_48K }, ..Default::default() }).ok();
        }
        let Some(input) = self.input else { return Ok(()) };
        // Up to two 10 ms batches tolerate a late processing turn. Never process
        // PCM on the frame callback and never build a whole recording on stack.
        for _ in 0..2 {
            let Ok(audio) = input.read() else { break };
            let buffer = ByteBuffer(audio.range.buffer);
            let mut bytes = [0; 640];
            if audio.range.length as usize <= bytes.len()
                && buffer.read(audio.range.offset, &mut bytes[..audio.range.length as usize]).is_ok() {
                for sample in bytes[..audio.range.length as usize].chunks_exact(4) {
                    self.peak = self.peak.max(f32::from_le_bytes(sample.try_into().unwrap()).abs());
                }
            }
            self.releases.release(buffer);
        }
        self.turns += 1;
        if self.turns % 10 == 0 {
            let _ = Processing::send(ProcessingMessage { kind: 1, values: [self.peak.to_bits(), 0, 0], ..Default::default() });
            self.peak = 0.0;
        }
        Ok(())
    }
    fn on_audio(&mut self, ctx: &Ctx) -> Result<()> {
        // Just a scalar handoff and an ordinary scene command on the frame side.
        if let Ok(message) = Processing::receive() {
            let height = f32::from_bits(message.values[0]).clamp(0.02, 1.0) * 2.0;
            ctx.stage_edit().set_self_transform(&Transform { translation: Vec3::new(0.0, 1.0, -3.0),
                scale: Vec3::new(0.25, height, 0.25), ..Default::default() })?;
        }
        Ok(())
    }
}
