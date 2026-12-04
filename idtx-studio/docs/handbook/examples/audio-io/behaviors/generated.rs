use idtx_behavior_sdk::{prelude::*, abi::media::*, buffer::BufferRange};
#[path = "support.rs"]
mod support;

#[derive(Default)]
pub struct Generated {
    outputs: [Option<AudioOutput>; 2],
    tones: [Option<BufferRange>; 2],
    releases: support::Releases,
}

#[behavior(kind = "runtime")]
impl Generated {
    fn on_start(&mut self, ctx: &Ctx) -> Result<()> {
        if support::config(ctx)?.enabled { Processing::start()?; }
        Ok(())
    }
    fn on_media(&mut self, _ctx: &Ctx) -> Result<()> {
        self.releases.retry();
        // Independent rates and sample representations; conversion/mixing is
        // native worker work. No microphone or network capability is needed.
        let formats = [AudioFormat::MONO_48K,
            AudioFormat { sample_rate: 22_050, representation: PCM_I16, ..AudioFormat::MONO_48K }];
        for i in 0..2 {
            if self.outputs[i].is_none() {
                self.outputs[i] = AudioOutput::open(AudioStreamConfig { format: formats[i], ..Default::default() }).ok();
            }
            if self.tones[i].is_none() {
                self.tones[i] = support::tone(formats[i], if i == 0 { 480 } else { 294 },
                    if i == 0 { 120 } else { 147 }, &mut self.releases).ok();
            }
            if let (Some(output), Some(tone)) = (self.outputs[i], self.tones[i]) { support::fill(output, tone); }
        }
        Ok(())
    }
}
