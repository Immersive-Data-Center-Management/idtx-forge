use idtx_behavior_sdk::{prelude::*, abi::media::*, buffer::BufferRange};
#[path = "support.rs"]
mod support;

#[derive(Default)]
pub struct Duplex {
    input: Option<AudioInput>,
    remote: Option<AudioOutput>,
    generated: Option<AudioOutput>,
    tone: Option<BufferRange>,
    socket: Option<WebSocket>,
    releases: support::Releases,
}

#[behavior(kind = "runtime")]
impl Duplex {
    fn on_start(&mut self, ctx: &Ctx) -> Result<()> {
        if support::config(ctx)?.enabled {
            AudioDevices::request_microphone_permission()?;
            Processing::start()?;
        }
        Ok(())
    }
    fn on_media(&mut self, ctx: &Ctx) -> Result<()> {
        self.releases.retry();
        let format = AudioFormat { sample_rate: 16_000, ..AudioFormat::MONO_48K };
        if self.socket.is_none() {
            let config = support::config(ctx)?;
            self.socket = WebSocket::connect(config.relay.as_str()).ok();
        }
        if self.input.is_none() && matches!(AudioDevices::status()?.permission, PERMISSION_GRANTED | PERMISSION_SYSTEM_CONTROLLED) {
            self.input = AudioInput::open(AudioStreamConfig { format, ..Default::default() }).ok();
        }
        if self.remote.is_none() { self.remote = AudioOutput::open(AudioStreamConfig { format, ..Default::default() }).ok(); }
        if self.generated.is_none() { self.generated = AudioOutput::open(AudioStreamConfig { format: AudioFormat::MONO_48K, ..Default::default() }).ok(); }
        if self.tone.is_none() { self.tone = support::tone(AudioFormat::MONO_48K, 480, 120, &mut self.releases).ok(); }
        if let (Some(output), Some(tone)) = (self.generated, self.tone) { support::fill(output, tone); }
        let Some(socket) = self.socket else { return Ok(()) };
        if socket.status()?.state != RUNNING { return Ok(()); }
        for _ in 0..2 {
            if let Some(input) = self.input {
                if let Ok(audio) = input.read() {
                    // Project protocol: each binary message is mono 16 kHz f32le PCM.
                    // The path is host-buffer backed; no PCM enters a render hook.
                    let _ = socket.send_binary(audio.range);
                    self.releases.release(ByteBuffer(audio.range.buffer));
                }
            }
            if let Ok(message) = socket.receive() {
                if message.kind == MESSAGE_BINARY && message.range.length % format.frame_bytes() as u32 == 0 {
                    if let Some(output) = self.remote { let _ = output.enqueue(message.range); }
                }
                self.releases.release(ByteBuffer(message.range.buffer));
            }
        }
        Ok(())
    }
}
