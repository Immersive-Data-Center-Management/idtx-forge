//! Critical threads publish fixed records; only the control worker formats or
//! writes them. A stalled trace sink loses records explicitly instead of stalling
//! rendering or growing memory. Raw traces support external tail comparisons.
use super::*;
use std::{io::{BufWriter, Write}, path::PathBuf};

static PATH: OnceLock<PathBuf> = OnceLock::new();
pub(super) fn configure(path: PathBuf) { let _ = PATH.set(path); }

#[derive(Clone, Copy)]
struct Frame {
    timestamp: u64, cpu: u64, interval: u64, handoff: u64,
    operations: usize, bytes: usize, rejected: u64,
}
pub(super) struct TraceQueue {
    frames: Queue<Frame>, enabled: AtomicBool, lost: AtomicU64, last: AtomicU64,
}
impl TraceQueue {
    pub fn new() -> Self { Self { frames: Queue::new(512), enabled: AtomicBool::new(false), lost: AtomicU64::new(0), last: AtomicU64::new(0) } }
    pub fn record(&self, start: Instant, timestamp: u64, metrics: HandoffMetrics) {
        if !self.enabled.load(Ordering::Relaxed) { return; }
        let previous = self.last.swap(timestamp, Ordering::Relaxed);
        let frame = Frame { timestamp, cpu: start.elapsed().as_nanos() as u64,
            interval: if previous == 0 { 0 } else { timestamp.saturating_sub(previous) },
            handoff: metrics.native_ns, operations: metrics.operations, bytes: metrics.bytes, rejected: metrics.rejected };
        if !self.frames.push(frame) { self.lost.fetch_add(1, Ordering::Relaxed); }
    }
}

pub(super) struct Sink { writer: Option<BufWriter<std::fs::File>>, flushed: Instant }
impl Sink {
    pub fn finish(&mut self, shared: &Shared) {
        for _ in 0..8 { self.drain(shared); }
        if let Some(writer) = &mut self.writer { let _ = writer.flush(); }
    }
    pub fn new<B: DeviceBackend>(shared: &Shared) -> Self {
        let path = std::env::var_os("IDTX_AUDIO_TRACE").map(PathBuf::from).or_else(|| PATH.get().cloned());
        let writer = path.and_then(|path| match std::fs::File::create(&path) {
            Ok(file) => {
                let mut writer = BufWriter::with_capacity(64 * 1024, file);
                let _ = writeln!(writer, "{{\"schema\":1,\"os\":\"{}\",\"arch\":\"{}\",\"backend\":\"{}\",\"gpu_ns\":null,\"reprojection\":null,\"thermal_state\":null}}",
                    std::env::consts::OS, std::env::consts::ARCH, std::any::type_name::<B>());
                shared.trace.enabled.store(true, Ordering::Release);
                Some(writer)
            }
            Err(error) => { eprintln!("audio trace {}: {error}", path.display()); None }
        });
        Self { writer, flushed: Instant::now() }
    }
    pub fn drain(&mut self, shared: &Shared) {
        let Some(writer) = &mut self.writer else { return };
        let (drops, underruns, queued) = shared.audio.counters();
        for _ in 0..64 {
            let Some(f) = shared.trace.frames.pop() else { break };
            if writeln!(writer, "{{\"timestamp_ns\":{},\"cpu_frame_ns\":{},\"presentation_interval_ns\":{},\"audio_handoff_ns\":{},\"operations\":{},\"bytes\":{},\"rejected\":{},\"dropped_audio_frames\":{},\"underrun_audio_frames\":{},\"queued_audio_frames\":{},\"lost_trace_records\":{}}}",
                f.timestamp, f.cpu, f.interval, f.handoff, f.operations, f.bytes, f.rejected,
                drops, underruns, queued, shared.trace.lost.load(Ordering::Relaxed)).is_err() {
                shared.trace.enabled.store(false, Ordering::Release);
                self.writer = None;
                break;
            }
        }
        if self.flushed.elapsed() >= Duration::from_secs(1) {
            if let Some(writer) = &mut self.writer { let _ = writer.flush(); }
            self.flushed = Instant::now();
        }
    }
}
