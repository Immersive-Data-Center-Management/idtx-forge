use super::*;
use crate::pcm::{decode, encode, Resampler};

const DEVICE_BLOCKS: usize = 8;
const PERIOD: Duration = Duration::from_millis(5);

#[derive(Clone, Copy)]
struct RawBlock {
    data: [u8; PCM_BLOCK_BYTES],
    length: usize,
    timestamp: u64,
    sequence: u64,
    epoch: u64,
}
impl Default for RawBlock {
    fn default() -> Self { Self { data: [0; PCM_BLOCK_BYTES], length: 0, timestamp: 0, sequence: 0, epoch: 0 } }
}
#[derive(Clone, Copy)]
struct OutputBlock { range: BufferRange, epoch: u64 }
#[derive(Clone, Copy)]
struct Captured { buffer: AudioBuffer, epoch: u64 }

struct Stream {
    control: Slot<()>,
    id: AtomicU64,
    owner: AtomicU64,
    config: Slot<AudioStreamConfig>,
    state: AtomicU32,
    error: AtomicU32,
    closed: AtomicBool,
    mute: AtomicBool,
    gain: AtomicU32,
    epoch: AtomicU64,
    ready_epoch: AtomicU64,
    cutoff_ns: AtomicU64,
    processed_terminal: AtomicBool,
    queued: AtomicU32,
    dropped: AtomicU64,
    underruns: AtomicU64,
    sequence: AtomicU64,
    timestamp: AtomicU64,
    discontinuities: AtomicU32,
    capture: Queue<Captured>,
    output: Queue<OutputBlock>,
}
impl Stream {
    fn new() -> Self {
        Self { control: Slot::new(()), id: AtomicU64::new(0), owner: AtomicU64::new(0), config: Slot::new(Default::default()),
            state: AtomicU32::new(0), error: AtomicU32::new(0), closed: AtomicBool::new(false),
            mute: AtomicBool::new(false), gain: AtomicU32::new(1.0f32.to_bits()), epoch: AtomicU64::new(0),
            ready_epoch: AtomicU64::new(0), cutoff_ns: AtomicU64::new(0),
            processed_terminal: AtomicBool::new(false),
            queued: AtomicU32::new(0), dropped: AtomicU64::new(0), underruns: AtomicU64::new(0),
            sequence: AtomicU64::new(0), timestamp: AtomicU64::new(0), discontinuities: AtomicU32::new(0),
            capture: Queue::new(STREAM_BLOCKS), output: Queue::new(STREAM_BLOCKS) }
    }
    fn active(&self, shared: &Shared) -> bool {
        matches!(self.state.load(Ordering::Acquire), ACCEPTED | RUNNING | DRAINING)
            && !self.closed.load(Ordering::Acquire) && shared.owner_alive(self.owner.load(Ordering::Acquire))
    }
}

#[derive(Clone, Copy, Default)]
struct RouteInfo { format: AudioFormat, device: u64 }
struct Route {
    info: Slot<RouteInfo>,
    ready: AtomicBool,
    error: AtomicU32,
    queue: Queue<RawBlock>,
    sequence: AtomicU64,
    played: AtomicU64,
    playback_end: AtomicU64,
    latency: AtomicU64,
    drops: AtomicU64,
    generation: AtomicU64,
}
impl Route {
    fn new() -> Self { Self { info: Slot::new(Default::default()), ready: AtomicBool::new(false),
        error: AtomicU32::new(0), queue: Queue::new(DEVICE_BLOCKS), sequence: AtomicU64::new(0),
        played: AtomicU64::new(0), playback_end: AtomicU64::new(0), latency: AtomicU64::new(u64::MAX),
        drops: AtomicU64::new(0), generation: AtomicU64::new(1) } }
}

pub(crate) struct Audio {
    streams: Box<[Stream]>,
    devices: Slot<([AudioDeviceInfo; MAX_DEVICES], AudioDevicesStatus)>,
    permission_requested: AtomicBool,
    refresh_requested: AtomicBool,
    input: Route,
    output: Route,
    pub output_epoch: AtomicU64,
}
impl Audio {
    #[cfg(feature = "metrics")]
    pub(crate) fn counters(&self) -> (u64, u64, u64) {
        self.streams.iter().fold((0, 0, 0), |(d, u, q), s| (
            d + s.dropped.load(Ordering::Relaxed), u + s.underruns.load(Ordering::Relaxed),
            q + u64::from(s.queued.load(Ordering::Relaxed))))
    }
    pub fn new() -> Self {
        Self { streams: (0..MAX_STREAMS).map(|_| Stream::new()).collect(),
            devices: Slot::new(([AudioDeviceInfo::default(); MAX_DEVICES], AudioDevicesStatus::default())),
            permission_requested: AtomicBool::new(false), refresh_requested: AtomicBool::new(false),
            input: Route::new(), output: Route::new(), output_epoch: AtomicU64::new(1) }
    }
    pub fn has_owner(&self, owner: u64) -> bool {
        self.streams.iter().any(|s| s.id.load(Ordering::Acquire) != 0 && s.owner.load(Ordering::Acquire) == owner)
    }
    pub fn interrupt_all(&self) {
        for s in &self.streams {
            let state = s.state.load(Ordering::Acquire);
            if matches!(state, ACCEPTED | RUNNING | DRAINING) {
                s.error.store(ErrorCode::Interrupted.as_u32(), Ordering::Relaxed);
                s.state.compare_exchange(state, STREAM_INTERRUPTED, Ordering::Release, Ordering::Relaxed).ok();
                s.epoch.fetch_add(1, Ordering::Release);
            }
        }
        self.output_epoch.fetch_add(1, Ordering::Release);
    }
    fn stream(&self, owner: u64, id: u64) -> Result<&Stream> {
        let s = self.streams.get(index(id)).ok_or(ErrorCode::StaleHandle)?;
        if id == 0 || s.id.load(Ordering::Acquire) != id || s.owner.load(Ordering::Acquire) != owner
            || s.closed.load(Ordering::Acquire) { return Err(ErrorCode::StaleHandle); }
        Ok(s)
    }
}

impl Client {
    pub fn devices(&self) -> Result<AudioDevicesStatus> {
        self.check()?;
        let status = self.shared.audio.devices.try_get().ok_or(ErrorCode::WouldBlock)?.1;
        if status.revision == 0 { self.shared.audio.refresh_requested.store(true, Ordering::Release); }
        Ok(status)
    }
    pub fn device(&self, index: usize) -> Result<AudioDeviceInfo> {
        self.check()?;
        let snapshot = self.shared.audio.devices.try_get().ok_or(ErrorCode::WouldBlock)?;
        if index >= snapshot.1.count as usize { return Err(ErrorCode::NotFound); }
        Ok(snapshot.0[index])
    }
    pub fn refresh_devices(&self) -> Result<()> {
        self.check()?; self.shared.audio.refresh_requested.store(true, Ordering::Release); Ok(())
    }
    pub fn request_permission(&self) -> Result<()> {
        self.check()?; self.shared.audio.permission_requested.store(true, Ordering::Release); Ok(())
    }
    pub fn audio_open(&self, direction: u32, mut config: AudioStreamConfig) -> Result<u64> {
        let _owner = self.owner_guard()?;
        if self.shared.suspended.load(Ordering::Acquire) || platform::suspended() { return Err(ErrorCode::Interrupted); }
        if !config.format.is_valid() { return Err(ErrorCode::UnsupportedFormat); }
        if config.voice_processing != 0 { return Err(ErrorCode::Unsupported); }
        if config.queue_frames == 0 { config.queue_frames = config.format.sample_rate * 80 / 1000; }
        if config.queue_frames > config.format.sample_rate * 80 / 1000
            || config.queue_frames < config.format.sample_rate / 100 { return Err(ErrorCode::SizeLimit); }
        let (start, end) = match direction {
            INPUT => (0, self.limits.inputs.min(MAX_INPUTS)),
            OUTPUT => (MAX_INPUTS, MAX_INPUTS + self.limits.outputs.min(MAX_OUTPUTS)),
            _ => return Err(ErrorCode::InvalidArgument),
        };
        let owned = self.shared.audio.streams.iter().filter(|s| s.id.load(Ordering::Acquire) != 0
            && s.owner.load(Ordering::Acquire) == self.owner).count();
        if owned >= MAX_OWNER_STREAMS { return Err(ErrorCode::SizeLimit); }
        for i in start..end {
            let s = &self.shared.audio.streams[i];
            let Some(_control) = s.control.try_get() else { continue };
            let Some(mut stored) = s.config.try_get() else { continue };
            if s.id.load(Ordering::Acquire) != 0 { continue; }
            let id = identity(&self.shared.next, i)?;
            *stored = config;
            s.owner.store(self.owner, Ordering::Relaxed);
            s.error.store(0, Ordering::Relaxed);
            s.closed.store(false, Ordering::Relaxed);
            s.mute.store(false, Ordering::Relaxed);
            s.gain.store(1.0f32.to_bits(), Ordering::Relaxed);
            s.epoch.fetch_add(1, Ordering::Relaxed);
            s.ready_epoch.store(0, Ordering::Relaxed);
            s.cutoff_ns.store(self.shared.now(), Ordering::Relaxed);
            s.processed_terminal.store(false, Ordering::Relaxed);
            s.queued.store(0, Ordering::Relaxed);
            s.dropped.store(0, Ordering::Relaxed);
            s.underruns.store(0, Ordering::Relaxed);
            s.sequence.store(0, Ordering::Relaxed);
            s.discontinuities.store(0, Ordering::Relaxed);
            s.state.store(ACCEPTED, Ordering::Release);
            s.id.store(id, Ordering::Release);
            return Ok(id);
        }
        Err(ErrorCode::SizeLimit)
    }
    pub fn audio_status(&self, id: u64) -> Result<AudioStreamStatus> {
        self.check()?;
        let s = self.shared.audio.stream(self.owner, id)?;
        let _control = s.control.try_get().ok_or(ErrorCode::WouldBlock)?;
        self.shared.audio.stream(self.owner, id)?;
        let config = *s.config.try_get().ok_or(ErrorCode::WouldBlock)?;
        let route = if index(id) < MAX_INPUTS { &self.shared.audio.input } else { &self.shared.audio.output };
        let device = *route.info.try_get().ok_or(ErrorCode::WouldBlock)?;
        let queued = s.queued.load(Ordering::Acquire);
        let input = index(id) < MAX_INPUTS;
        let timestamp = if input { s.timestamp.load(Ordering::Relaxed) } else { route.playback_end.load(Ordering::Acquire) };
        let device_latency = route.latency.load(Ordering::Relaxed);
        let latency_ns = if input && timestamp != 0 { self.shared.now().saturating_sub(timestamp) }
            else if !input && device_latency != u64::MAX {
                device_latency.saturating_add(queued as u64 * 1_000_000_000 / u64::from(config.format.sample_rate))
                    .saturating_add(route.queue.len().unwrap_or(DEVICE_BLOCKS) as u64 * 10_000_000)
            } else { u64::MAX };
        Ok(AudioStreamStatus { state: s.state.load(Ordering::Acquire), error: s.error.load(Ordering::Acquire),
            format: config.format, device_format: device.format, queued_frames: queued,
            writable_frames: config.queue_frames.saturating_sub(queued), dropped_frames: s.dropped.load(Ordering::Relaxed),
            underrun_frames: s.underruns.load(Ordering::Relaxed), timestamp_ns: timestamp,
            sequence: s.sequence.load(Ordering::Relaxed), effective_device: device.device,
            discontinuities: s.discontinuities.load(Ordering::Relaxed), voice_processing_effective: 0, latency_ns })
    }
    /// Stop/close do not consume a queue slot and remain available under overload.
    pub fn audio_control(&self, id: u64, operation: u32, value: f32) -> Result<()> {
        self.check()?;
        let s = self.shared.audio.stream(self.owner, id)?;
        let _control = s.control.try_get().ok_or(ErrorCode::WouldBlock)?;
        self.shared.audio.stream(self.owner, id)?;
        match operation {
            CONTROL_STOP | CONTROL_CLOSE => {
                s.state.store(STOPPED, Ordering::Release);
                if operation == CONTROL_CLOSE { s.closed.store(true, Ordering::Release); }
            }
            CONTROL_FLUSH => {}
            CONTROL_MUTE if value == 0.0 || value == 1.0 => { s.mute.store(value != 0.0, Ordering::Release); }
            CONTROL_GAIN if index(id) >= MAX_INPUTS && value.is_finite() && (0.0..=4.0).contains(&value) => {
                s.gain.store(value.to_bits(), Ordering::Release);
                return Ok(());
            }
            CONTROL_FINISH if index(id) >= MAX_INPUTS => {
                s.state.compare_exchange(RUNNING, DRAINING, Ordering::Release, Ordering::Relaxed)
                    .map_err(|_| ErrorCode::InvalidArgument)?;
                return Ok(());
            }
            _ => return Err(ErrorCode::InvalidArgument),
        }
        s.epoch.fetch_add(1, Ordering::Release);
        s.cutoff_ns.store(self.shared.now(), Ordering::Release);
        // The two mixed periods plus a callback's partial period are committed.
        // Invalidating them for one stream would discard other owners' audio.
        self.shared.notify(self.owner);
        Ok(())
    }
    pub fn audio_capture(&self, id: u64) -> Result<AudioBuffer> {
        self.check()?;
        if platform::suspended() || self.shared.suspended.load(Ordering::Acquire) { return Err(ErrorCode::Interrupted); }
        if index(id) >= MAX_INPUTS { return Err(ErrorCode::InvalidArgument); }
        let s = self.shared.audio.stream(self.owner, id)?;
        let _control = s.control.try_get().ok_or(ErrorCode::WouldBlock)?;
        self.shared.audio.stream(self.owner, id)?;
        let epoch = s.epoch.load(Ordering::Acquire);
        if s.ready_epoch.load(Ordering::Acquire) != epoch { return Err(ErrorCode::WouldBlock); }
        if s.state.load(Ordering::Acquire) != RUNNING || s.mute.load(Ordering::Acquire) { return Err(ErrorCode::WouldBlock); }
        let captured = s.capture.pop_with(|b| {
            if b.epoch != epoch { return Err(ErrorCode::Interrupted); }
            self.shared.buffers.receive(self.owner, b.buffer.range.buffer)
        })?
            .ok_or(ErrorCode::WouldBlock)?;
        let b = captured.buffer;
        s.queued.fetch_sub(b.frames, Ordering::Relaxed);
        // Ownership transfer is the read's linearization point. A concurrent OS
        // interruption may follow it; the already-owned buffer remains readable.
        Ok(b)
    }
    pub fn audio_enqueue(&self, id: u64, range: BufferRange) -> Result<()> {
        self.check()?;
        if index(id) < MAX_INPUTS { return Err(ErrorCode::InvalidArgument); }
        let s = self.shared.audio.stream(self.owner, id)?;
        let _control = s.control.try_get().ok_or(ErrorCode::WouldBlock)?;
        self.shared.audio.stream(self.owner, id)?;
        if s.ready_epoch.load(Ordering::Acquire) != s.epoch.load(Ordering::Acquire) { return Err(ErrorCode::WouldBlock); }
        let config = *s.config.try_get().ok_or(ErrorCode::WouldBlock)?;
        if s.state.load(Ordering::Acquire) != RUNNING { return Err(ErrorCode::WouldBlock); }
        let fb = config.format.frame_bytes() as u32;
        if range.length == 0 || range.length % fb != 0 || range.offset % fb != 0 { return Err(ErrorCode::InvalidArgument); }
        let frames = range.length / fb;
        if frames > config.queue_frames { return Err(ErrorCode::SizeLimit); }
        self.shared.buffers.retain(self.owner, range, true)?;
        let old = s.queued.fetch_add(frames, Ordering::AcqRel);
        let block = OutputBlock { range, epoch: s.epoch.load(Ordering::Acquire) };
        if old.saturating_add(frames) > config.queue_frames || !s.output.push(block) {
            s.queued.fetch_sub(frames, Ordering::Relaxed);
            let _ = self.shared.buffers.release(self.owner, range.buffer, true);
            return Err(ErrorCode::WouldBlock);
        }
        Ok(())
    }
}

/// Worker-owned backend. Enumeration/open/close are allowed to block here.
/// Their progress is independent of the mix executor and rendering.
pub trait DeviceBackend: Send + 'static {
    fn devices(&mut self) -> Result<Vec<AudioDeviceInfo>>;
    fn discovery_truncated(&self) -> bool { false }
    fn permission(&mut self, request: bool) -> u32;
    fn open(&mut self, direction: u32, device: u64, port: DevicePort) -> Result<(AudioFormat, u64)>;
    fn close(&mut self, direction: u32);
}

/// The only API a native callback receives. It transfers bytes and counters; no
/// mixing, resampling, locks, guest execution or allocation takes place here.
pub struct DevicePort {
    shared: Arc<Shared>,
    direction: u32,
    current: Option<RawBlock>,
    offset: usize,
    generation: u64,
}
impl DevicePort {
    fn new(shared: Arc<Shared>, direction: u32) -> Self {
        let route = if direction == INPUT { &shared.audio.input } else { &shared.audio.output };
        let generation = route.generation.load(Ordering::Acquire);
        Self { shared, direction, current: None, offset: 0, generation }
    }
    pub fn clock_ns(&self) -> u64 { self.shared.now() }
    pub fn failure_callback(&self) -> impl Fn(ErrorCode) + Send + 'static {
        let shared = self.shared.clone();
        let direction = self.direction;
        let generation = self.generation;
        move |error| {
            let route = if direction == INPUT { &shared.audio.input } else { &shared.audio.output };
            if route.generation.load(Ordering::Acquire) == generation { route.error.store(error.as_u32(), Ordering::Release); }
        }
    }
    pub fn failed(&self, error: ErrorCode) {
        let route = if self.direction == INPUT { &self.shared.audio.input } else { &self.shared.audio.output };
        if route.generation.load(Ordering::Acquire) == self.generation { route.error.store(error.as_u32(), Ordering::Release); }
    }
    pub fn capture(&mut self, bytes: &[u8], format: AudioFormat, timestamp_ns: u64) {
        if self.shared.suspended.load(Ordering::Acquire) || platform::suspended() { return; }
        let route = &self.shared.audio.input;
        if route.generation.load(Ordering::Acquire) != self.generation { return; }
        route.latency.store(self.clock_ns().saturating_sub(timestamp_ns), Ordering::Relaxed);
        let frame_bytes = format.frame_bytes();
        let block_bytes = PCM_BLOCK_BYTES / frame_bytes * frame_bytes;
        // Maximum four blocks per native period; excess is explicitly dropped.
        for (i, chunk) in bytes.chunks(block_bytes).take(4).enumerate() {
            let mut block = RawBlock { length: chunk.len() / frame_bytes * frame_bytes,
                timestamp: timestamp_ns + (i * block_bytes / frame_bytes) as u64 * 1_000_000_000 / u64::from(format.sample_rate),
                sequence: route.sequence.fetch_add(1, Ordering::Relaxed), epoch: self.generation, ..Default::default() };
            block.data[..block.length].copy_from_slice(&chunk[..block.length]);
            if !route.queue.push(block) { route.drops.fetch_add((block.length / frame_bytes) as u64, Ordering::Relaxed); }
        }
        if bytes.len() > block_bytes * 4 { route.drops.fetch_add(((bytes.len() - block_bytes * 4) / frame_bytes) as u64, Ordering::Relaxed); }
    }
    pub fn playback(&mut self, bytes: &mut [u8], format: AudioFormat, playback_ns: u64) {
        bytes.fill(0);
        if self.shared.suspended.load(Ordering::Acquire) || platform::suspended() { return; }
        let route = &self.shared.audio.output;
        if route.generation.load(Ordering::Acquire) != self.generation { return; }
        route.latency.store(playback_ns.saturating_sub(self.clock_ns()), Ordering::Relaxed);
        let epoch = self.shared.audio.output_epoch.load(Ordering::Acquire);
        let mut written = 0;
        for _ in 0..DEVICE_BLOCKS + 1 {
            if self.current.as_ref().is_some_and(|b| b.epoch != epoch || self.offset >= b.length) { self.current = None; }
            if self.current.is_none() { self.current = route.queue.pop(); self.offset = 0; }
            let Some(block) = &self.current else { break };
            if block.epoch != epoch { self.current = None; continue; }
            let n = (bytes.len() - written).min(block.length - self.offset);
            bytes[written..written + n].copy_from_slice(&block.data[self.offset..self.offset + n]);
            written += n; self.offset += n;
            if self.offset == block.length {
                route.playback_end.store(playback_ns + (written / format.frame_bytes()) as u64 * 1_000_000_000 / u64::from(format.sample_rate), Ordering::Release);
                route.played.store(block.sequence, Ordering::Release);
            }
            if written == bytes.len() { break; }
        }
        if written < bytes.len() { route.drops.fetch_add(((bytes.len() - written) / format.frame_bytes()) as u64, Ordering::Relaxed); }
    }
}

#[cfg(not(feature = "native"))]
pub(crate) struct UnavailableBackend;
#[cfg(not(feature = "native"))]
impl DeviceBackend for UnavailableBackend {
    fn devices(&mut self) -> Result<Vec<AudioDeviceInfo>> { Err(ErrorCode::Unsupported) }
    fn permission(&mut self, _: bool) -> u32 { PERMISSION_UNKNOWN }
    fn open(&mut self, _: u32, _: u64, _: DevicePort) -> Result<(AudioFormat, u64)> { Err(ErrorCode::Unsupported) }
    fn close(&mut self, _: u32) {}
}

/// Deterministic fake; callers drive native periods explicitly via its ports.
#[derive(Default)]
pub struct FakeBackend { pub input: Option<DevicePort>, pub output: Option<DevicePort> }
impl DeviceBackend for FakeBackend {
    fn devices(&mut self) -> Result<Vec<AudioDeviceInfo>> {
        Ok([INPUT, OUTPUT].map(|direction| AudioDeviceInfo { id: u64::from(direction), direction,
            flags: DEVICE_AVAILABLE | DEVICE_DEFAULT, ..Default::default() }).to_vec())
    }
    fn permission(&mut self, _: bool) -> u32 { PERMISSION_GRANTED }
    fn open(&mut self, direction: u32, device: u64, port: DevicePort) -> Result<(AudioFormat, u64)> {
        if device != 0 && device != u64::from(direction) { return Err(ErrorCode::Unavailable); }
        if direction == INPUT { self.input = Some(port); } else { self.output = Some(port); }
        Ok((AudioFormat::STEREO_48K, u64::from(direction)))
    }
    fn close(&mut self, direction: u32) { if direction == INPUT { self.input = None; } else { self.output = None; } }
}

pub(crate) fn control_loop(shared: Arc<Shared>, mut backend: impl DeviceBackend) {
    #[cfg(feature = "metrics")]
    let mut trace = trace_sink(&shared, &backend);
    let mut refreshed = Instant::now() - Duration::from_secs(10);
    while !shared.shutdown.load(Ordering::Acquire) {
        let paused = platform::suspended();
        if shared.suspended.swap(paused, Ordering::AcqRel) != paused {
            if paused { shared.audio.interrupt_all(); }
            shared.audio.refresh_requested.store(true, Ordering::Release);
        }
        let audio_active = shared.audio.streams.iter().any(|s| s.active(&shared));
        let watching = shared.audio.devices.try_get().is_some_and(|s| s.1.revision != 0)
            && shared.owners.iter().any(|s| s.id.load(Ordering::Acquire) != 0);
        if shared.audio.refresh_requested.swap(false, Ordering::AcqRel) || ((audio_active || watching) && refreshed.elapsed() >= Duration::from_secs(1))
            || shared.audio.permission_requested.load(Ordering::Acquire) {
            refresh(&shared, &mut backend);
            refreshed = Instant::now();
        }
        control_step(&shared, &mut backend);
        reclaim(&shared);
        #[cfg(feature = "metrics")]
        trace.drain(&shared);
        let owners = shared.owners.iter().any(|s| s.id.load(Ordering::Acquire) != 0);
        std::thread::park_timeout(if owners { PERIOD } else { Duration::from_millis(50) });
    }
    #[cfg(feature = "metrics")]
    trace.finish(&shared);
    backend.close(INPUT); backend.close(OUTPUT);
    shared.shutdown_complete.store(true, Ordering::Release);
}

#[cfg(feature = "metrics")]
fn trace_sink<B: DeviceBackend>(shared: &Shared, _: &B) -> crate::trace::Sink { crate::trace::Sink::new::<B>(shared) }

fn refresh(shared: &Shared, backend: &mut impl DeviceBackend) {
    let permission = backend.permission(shared.audio.permission_requested.swap(false, Ordering::AcqRel));
    let devices = backend.devices();
    let truncated = backend.discovery_truncated();
    if let Some(mut snapshot) = shared.audio.devices.try_get() {
        let old = *snapshot;
        snapshot.0.fill(AudioDeviceInfo::default());
        snapshot.1.count = 0;
        snapshot.1.permission = permission;
        snapshot.1.error = devices.as_ref().err().map_or(0, |e| e.as_u32());
        if let Ok(devices) = devices {
            if truncated || devices.len() > MAX_DEVICES { snapshot.1.error = ErrorCode::SizeLimit.as_u32(); }
            for (i, device) in devices.into_iter().take(MAX_DEVICES).enumerate() {
                snapshot.0[i] = device; snapshot.1.count += 1;
            }
        }
        if *snapshot != old {
            snapshot.1.revision += 1;
            for owner in &shared.owners { shared.notify(owner.id.load(Ordering::Acquire)); }
            if old.1.revision != 0 {
                for direction in [INPUT, OUTPUT] {
                    let route = if direction == INPUT { &shared.audio.input } else { &shared.audio.output };
                    if !route.ready.load(Ordering::Acquire) { continue; }
                    let default = |devices: &[AudioDeviceInfo]| devices.iter()
                        .find(|d| d.direction == direction && d.flags & DEVICE_DEFAULT != 0).map(|d| d.id);
                    let removed = route.info.try_get().is_some_and(|route| !snapshot.0.iter()
                        .any(|d| d.id == route.device && d.direction == direction && d.flags & DEVICE_AVAILABLE != 0));
                    let follows_default = shared.audio.streams.iter().enumerate().any(|(i, s)|
                        (if i < MAX_INPUTS { INPUT } else { OUTPUT }) == direction && s.active(shared)
                            && s.config.try_get().is_some_and(|c| c.device == 0));
                    let changed = default(&old.0) != default(&snapshot.0) && follows_default
                        && route.info.try_get().is_some_and(|r| Some(r.device) != default(&snapshot.0));
                    if removed || changed {
                        route.error.store(ErrorCode::Interrupted.as_u32(), Ordering::Release);
                    }
                }
                if old.1.permission != permission && matches!(permission, PERMISSION_DENIED | PERMISSION_RESTRICTED) {
                    shared.audio.input.error.store(ErrorCode::PermissionDenied.as_u32(), Ordering::Release);
                }
            }
        }
    }
}

fn control_step(shared: &Arc<Shared>, backend: &mut impl DeviceBackend) {
    for direction in [INPUT, OUTPUT] {
        let route = if direction == INPUT { &shared.audio.input } else { &shared.audio.output };
        let range = if direction == INPUT { 0..MAX_INPUTS } else { MAX_INPUTS..MAX_STREAMS };
        let error = route.error.swap(0, Ordering::AcqRel);
        for i in range.clone() {
            let s = &shared.audio.streams[i];
            if error != 0 && s.active(shared) {
                s.error.store(error, Ordering::Relaxed);
                s.state.store(STREAM_INTERRUPTED, Ordering::Release);
                s.epoch.fetch_add(1, Ordering::Release);
                shared.notify(s.owner.load(Ordering::Acquire));
            }
        }
        let any = range.clone().any(|i| shared.audio.streams[i].active(shared));
        if !any || shared.suspended.load(Ordering::Acquire) {
            if route.ready.swap(false, Ordering::AcqRel) {
                route.generation.fetch_add(1, Ordering::Release);
                shared.audio.output_epoch.fetch_add(1, Ordering::Release);
                backend.close(direction);
            }
        } else {
            for i in range {
                let s = &shared.audio.streams[i];
                if !s.active(shared) || s.state.load(Ordering::Acquire) != ACCEPTED { continue; }
                let id = s.id.load(Ordering::Acquire);
                let owner = s.owner.load(Ordering::Acquire);
                let Some(config) = s.config.try_get().map(|c| *c) else { continue };
                let already_open = route.ready.load(Ordering::Acquire);
                let result = if already_open {
                    route.info.try_get().ok_or(ErrorCode::WouldBlock).and_then(|r| {
                        let requested = if config.device == 0 {
                            shared.audio.devices.try_get().and_then(|snapshot| snapshot.0.iter()
                                .find(|d| d.direction == direction && d.flags & DEVICE_DEFAULT != 0).map(|d| d.id))
                        } else { Some(config.device) };
                        if requested == Some(r.device) { Ok((r.format, r.device)) } else { Err(ErrorCode::Busy) }
                    })
                } else if direction == INPUT && matches!(backend.permission(false), PERMISSION_DENIED | PERMISSION_RESTRICTED | PERMISSION_NOT_DETERMINED) {
                    Err(ErrorCode::PermissionDenied)
                } else {
                    backend.open(direction, config.device, DevicePort::new(shared.clone(), direction))
                };
                let Some(_control) = s.control.try_get() else {
                    if !already_open && result.is_ok() {
                        route.generation.fetch_add(1, Ordering::Release);
                        backend.close(direction);
                    }
                    continue;
                };
                if s.id.load(Ordering::Acquire) != id || s.owner.load(Ordering::Acquire) != owner
                    || !shared.owner_alive(owner) || s.closed.load(Ordering::Acquire)
                    || s.state.load(Ordering::Acquire) != ACCEPTED {
                    drop(_control);
                    if !already_open && result.is_ok() {
                        route.generation.fetch_add(1, Ordering::Release);
                        backend.close(direction);
                    }
                    continue;
                }
                match result {
                    Ok((format, device)) if format.is_valid() => {
                        if !already_open {
                            let Some(mut info) = route.info.try_get() else {
                                drop(_control);
                                route.generation.fetch_add(1, Ordering::Release);
                                backend.close(direction);
                                continue;
                            };
                            *info = RouteInfo { format, device };
                        }
                        route.ready.store(true, Ordering::Release);
                        // Stop/detach wins even if open completed much later.
                        if shared.owner_alive(s.owner.load(Ordering::Acquire)) {
                            s.state.compare_exchange(ACCEPTED, RUNNING, Ordering::Release, Ordering::Relaxed).ok();
                        }
                    }
                    Err(ErrorCode::WouldBlock) => continue,
                    result => {
                        let close = !already_open && result.is_ok();
                        s.error.store(result.err().unwrap_or(ErrorCode::UnsupportedFormat).as_u32(), Ordering::Relaxed);
                        s.state.compare_exchange(ACCEPTED, FAILED, Ordering::Release, Ordering::Relaxed).ok();
                        drop(_control);
                        if close { route.generation.fetch_add(1, Ordering::Release); backend.close(direction); }
                    }
                }
                shared.notify(s.owner.load(Ordering::Acquire));
            }
        }
    }
}

struct InputState { id: u64, epoch: u64, converter: Resampler, bytes: [u8; PCM_BLOCK_BYTES], frames: usize, timestamp: u64, native_sequence: Option<u64> }
impl InputState {
    fn new() -> Self { Self { id: 0, epoch: 0, converter: Resampler::new(48_000, 48_000), bytes: [0; PCM_BLOCK_BYTES], frames: 0, timestamp: 0, native_sequence: None } }
}
struct OutputState {
    id: u64, epoch: u64, range: Option<OutputBlock>, offset: u32,
    bytes: [u8; MAX_COPY_BYTES], cached: usize, cursor: usize,
    left: [f32; 2], right: [f32; 2], phase: f64, primed: bool, last_sequence: u64,
    drain_after: u64,
}
impl OutputState {
    fn new() -> Self { Self { id: 0, epoch: 0, range: None, offset: 0, bytes: [0; MAX_COPY_BYTES], cached: 0,
        cursor: 0, left: [0.0; 2], right: [0.0; 2], phase: 0.0, primed: false, last_sequence: 0, drain_after: 0 } }
    fn next(&mut self, shared: &Shared, s: &Stream, format: AudioFormat) -> Option<[f32; 2]> {
        let fb = format.frame_bytes();
        if self.cursor == self.cached {
            if self.range.is_some_and(|r| self.offset == r.range.length) {
                let r = self.range.take().unwrap();
                let _ = shared.buffers.release(s.owner.load(Ordering::Acquire), r.range.buffer, true);
            }
            if self.range.is_none() { self.range = s.output.pop(); self.offset = 0; }
            let r = self.range?;
            if r.epoch != self.epoch { return None; }
            let count = (r.range.length - self.offset).min(MAX_COPY_BYTES as u32 / fb as u32 * fb as u32);
            let range = BufferRange { offset: r.range.offset + self.offset, length: count, ..r.range };
            shared.buffers.read(s.owner.load(Ordering::Acquire), range, &mut self.bytes[..count as usize], true).ok()?;
            self.offset += count;
            self.cached = count as usize;
            self.cursor = 0;
        }
        let frame = decode(&self.bytes[self.cursor..self.cursor + fb], format);
        self.cursor += fb;
        s.queued.fetch_sub(1, Ordering::Relaxed);
        Some(frame)
    }
    fn sample(&mut self, shared: &Shared, s: &Stream, source: AudioFormat, destination: AudioFormat) -> Option<[f32; 2]> {
        if !self.primed {
            self.left = self.next(shared, s, source)?;
            self.right = self.left;
            self.primed = true;
            self.phase = 1.0;
        }
        for _ in 0..13 {
            if self.phase < 1.0 { break; }
            self.left = self.right;
            match self.next(shared, s, source) {
                Some(frame) => self.right = frame,
                None => { self.primed = false; return Some(self.left); }
            }
            self.phase -= 1.0;
        }
        let t = self.phase as f32;
        let frame = [self.left[0] + (self.right[0] - self.left[0]) * t,
                     self.left[1] + (self.right[1] - self.left[1]) * t];
        self.phase += f64::from(source.sample_rate) / f64::from(destination.sample_rate);
        Some(frame)
    }
}

struct Processor { inputs: Vec<InputState>, outputs: Vec<OutputState> }
impl Processor {
    fn new() -> Self { Self { inputs: (0..MAX_INPUTS).map(|_| InputState::new()).collect(),
        outputs: (0..MAX_OUTPUTS).map(|_| OutputState::new()).collect() } }
    fn step(&mut self, shared: &Shared) {
        for (i, s) in shared.audio.streams.iter().enumerate() {
            let id = s.id.load(Ordering::Acquire);
            if id == 0 { continue; }
            let epoch = s.epoch.load(Ordering::Acquire);
            let (old_id, old_epoch) = if i < MAX_INPUTS { (self.inputs[i].id, self.inputs[i].epoch) }
                else { let state = &self.outputs[i - MAX_INPUTS]; (state.id, state.epoch) };
            let active = s.active(shared);
            let reset = id != old_id || epoch != old_epoch || s.closed.load(Ordering::Acquire)
                || !shared.owner_alive(s.owner.load(Ordering::Acquire)) || (!active && !s.processed_terminal.load(Ordering::Acquire));
            if reset {
                let Some(_control) = s.control.try_get() else { continue };
                // Fixed-capacity disposal. This executor is never the renderer.
                for _ in 0..STREAM_BLOCKS {
                    if let Some(b) = s.capture.pop() { let _ = shared.buffers.release(s.owner.load(Ordering::Acquire), b.buffer.range.buffer, true); s.queued.fetch_sub(b.buffer.frames, Ordering::Relaxed); }
                    if let Some(b) = s.output.pop() { let _ = shared.buffers.release(s.owner.load(Ordering::Acquire), b.range.buffer, true); }
                }
                if i < MAX_INPUTS {
                    self.inputs[i] = InputState::new(); self.inputs[i].id = id; self.inputs[i].epoch = epoch;
                    s.discontinuities.fetch_add(1, Ordering::Release);
                } else {
                    let old = &mut self.outputs[i - MAX_INPUTS];
                    if let Some(b) = old.range.take() { let _ = shared.buffers.release(s.owner.load(Ordering::Acquire), b.range.buffer, true); }
                    *old = OutputState::new(); old.id = id; old.epoch = epoch;
                    s.queued.store(0, Ordering::Release);
                }
                if s.closed.load(Ordering::Acquire) || !shared.owner_alive(s.owner.load(Ordering::Acquire)) {
                    s.id.store(0, Ordering::Release);
                }
                s.ready_epoch.store(epoch, Ordering::Release);
                s.processed_terminal.store(!active, Ordering::Release);
            }
        }
        self.capture(shared);
        self.mix(shared);
    }
    fn capture(&mut self, shared: &Shared) {
        if !shared.audio.input.ready.load(Ordering::Acquire) { return; }
        let Some(route) = shared.audio.input.info.try_get().map(|r| *r) else { return };
        for _ in 0..4 {
            let Some(raw) = shared.audio.input.queue.pop() else { break };
            if raw.epoch != shared.audio.input.generation.load(Ordering::Acquire) { continue; }
            for (i, state) in self.inputs.iter_mut().enumerate() {
                let s = &shared.audio.streams[i];
                if !s.active(shared) || s.state.load(Ordering::Acquire) != RUNNING || s.mute.load(Ordering::Acquire) { continue; }
                let Some(config) = s.config.try_get().map(|c| *c) else { continue };
                if raw.timestamp < s.cutoff_ns.load(Ordering::Acquire) || s.ready_epoch.load(Ordering::Acquire) != s.epoch.load(Ordering::Acquire) { continue; }
                if state.native_sequence.is_some_and(|previous| previous + 1 != raw.sequence) {
                    let missed = raw.timestamp.saturating_sub(state.timestamp) * u64::from(config.format.sample_rate) / 1_000_000_000;
                    s.dropped.fetch_add(missed, Ordering::Relaxed);
                    s.discontinuities.fetch_add(1, Ordering::Release);
                    state.frames = 0; state.timestamp = 0;
                }
                state.native_sequence = Some(raw.sequence);
                if state.frames == 0 && state.timestamp == 0 {
                    state.converter = Resampler::new(route.format.sample_rate, config.format.sample_rate);
                    state.timestamp = raw.timestamp;
                }
                let fb = config.format.frame_bytes();
                let quantum = (config.format.sample_rate / 100) as usize;
                for bytes in raw.data[..raw.length].chunks_exact(route.format.frame_bytes()) {
                    state.converter.push(decode(bytes, route.format), |frame| {
                        encode(frame, config.format, &mut state.bytes[state.frames * fb..(state.frames + 1) * fb]);
                        state.frames += 1;
                        if state.frames == quantum {
                            let owner = s.owner.load(Ordering::Acquire);
                            let sequence = s.sequence.fetch_add(1, Ordering::Relaxed);
                            let queued = s.queued.load(Ordering::Acquire);
                            let created = if queued + quantum as u32 <= config.queue_frames {
                                shared.create_filled(owner, &state.bytes[..quantum * fb], MAX_OWNER_BUFFERS).ok()
                            } else { None };
                            let accepted = created.is_some_and(|id| {
                                let range = BufferRange { buffer: id, offset: 0, length: (quantum * fb) as u32 };
                                let buffer = AudioBuffer { range, format: config.format, timestamp_ns: state.timestamp,
                                    sequence, frames: quantum as u32, discontinuities: s.discontinuities.load(Ordering::Acquire) };
                                s.queued.fetch_add(quantum as u32, Ordering::Relaxed);
                                let accepted = s.capture.push(Captured { buffer, epoch: state.epoch });
                                if !accepted { s.queued.fetch_sub(quantum as u32, Ordering::Relaxed); let _ = shared.buffers.release(owner, id, true); }
                                accepted
                            });
                            if !accepted { s.dropped.fetch_add(quantum as u64, Ordering::Relaxed); s.discontinuities.fetch_add(1, Ordering::Release); }
                            s.timestamp.store(state.timestamp, Ordering::Relaxed);
                            state.timestamp += quantum as u64 * 1_000_000_000 / u64::from(config.format.sample_rate);
                            state.frames = 0;
                        }
                    });
                }
            }
        }
    }
    fn mix(&mut self, shared: &Shared) {
        let route = &shared.audio.output;
        if !route.ready.load(Ordering::Acquire) { return; }
        let Some(device) = route.info.try_get().map(|r| *r) else { return };
        let frames = (device.format.sample_rate / 100) as usize;
        let fb = device.format.frame_bytes();
        for _ in 0..2 {
            if route.queue.len().is_none_or(|n| n >= 2) { break; }
            let sequence = route.sequence.fetch_add(1, Ordering::Relaxed) + 1;
            let epoch = shared.audio.output_epoch.load(Ordering::Acquire);
            let mut mix = [[0.0f32; 2]; 960];
            for (i, state) in self.outputs.iter_mut().enumerate() {
                let s = &shared.audio.streams[MAX_INPUTS + i];
                if !s.active(shared) || s.state.load(Ordering::Acquire) == ACCEPTED { continue; }
                let Some(config) = s.config.try_get().map(|c| *c) else { continue };
                let gain = if s.mute.load(Ordering::Acquire) { 0.0 } else { f32::from_bits(s.gain.load(Ordering::Relaxed)) };
                for frame in &mut mix[..frames] {
                    if let Some(sample) = state.sample(shared, s, config.format, device.format) {
                        frame[0] += sample[0] * gain; frame[1] += sample[1] * gain;
                        state.last_sequence = sequence;
                        s.sequence.store(sequence, Ordering::Relaxed);
                    } else if s.state.load(Ordering::Acquire) == RUNNING { s.underruns.fetch_add(1, Ordering::Relaxed); }
                }
                if s.state.load(Ordering::Acquire) == DRAINING && s.queued.load(Ordering::Acquire) == 0 && !state.primed {
                    if state.drain_after == 0 && route.played.load(Ordering::Acquire) >= state.last_sequence {
                        state.drain_after = route.playback_end.load(Ordering::Acquire).max(1);
                    }
                    if state.drain_after != 0 && shared.now() >= state.drain_after {
                        s.state.compare_exchange(DRAINING, FINISHED, Ordering::Release, Ordering::Relaxed).ok();
                        shared.notify(s.owner.load(Ordering::Acquire));
                    }
                }
            }
            let mut block = RawBlock { length: frames * fb, sequence,
                epoch, ..Default::default() };
            for (sample, bytes) in mix[..frames].iter().zip(block.data[..block.length].chunks_exact_mut(fb)) { encode(*sample, device.format, bytes); }
            if !route.queue.push(block) { break; }
        }
    }
}

pub(crate) fn processing_loop(shared: Arc<Shared>) {
    let mut processor = Processor::new();
    while !shared.shutdown.load(Ordering::Acquire) {
        processor.step(&shared);
        let active = shared.audio.input.ready.load(Ordering::Acquire) || shared.audio.output.ready.load(Ordering::Acquire);
        std::thread::park_timeout(if active { PERIOD } else { Duration::from_millis(20) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn asynchronous_permission_results_refresh_without_an_open_stream() {
        struct PermissionBackend(Arc<AtomicU32>);
        impl DeviceBackend for PermissionBackend {
            fn devices(&mut self) -> Result<Vec<AudioDeviceInfo>> { FakeBackend::default().devices() }
            fn permission(&mut self, request: bool) -> u32 {
                if request { self.0.swap(PERMISSION_GRANTED, Ordering::AcqRel) }
                else { self.0.load(Ordering::Acquire) }
            }
            fn open(&mut self, _: u32, _: u64, _: DevicePort) -> Result<(AudioFormat, u64)> { panic!("permission test must not open hardware") }
            fn close(&mut self, _: u32) {}
        }
        let service = MediaService::start(PermissionBackend(Arc::new(AtomicU32::new(PERMISSION_NOT_DETERMINED))));
        let c = service.register(Default::default(), Limits::default()).unwrap();
        c.request_permission().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while c.devices().unwrap().permission != PERMISSION_GRANTED {
            assert!(Instant::now() < deadline, "permission completion never reached the immutable snapshot");
            std::thread::sleep(Duration::from_millis(10));
        }
        c.retire(); assert!(service.shutdown_and_wait(Duration::from_secs(1)));
    }

    #[test]
    fn continuous_capture_reuses_storage_instead_of_accumulating_hidden_references() {
        let service = MediaService::deterministic();
        let c = service.register(Default::default(), Limits::default()).unwrap();
        let mut fake = FakeBackend::default();
        refresh(&service.shared, &mut fake);
        let input = c.audio_open(INPUT, AudioStreamConfig { format: AudioFormat::STEREO_48K, ..Default::default() }).unwrap();
        control_step(&service.shared, &mut fake);
        let mut processor = Processor::new();
        processor.step(&service.shared);
        for _ in 0..1000 {
            fake.input.as_mut().unwrap().capture(&[0; 480 * 8], AudioFormat::STEREO_48K, c.clock_ns());
            processor.step(&service.shared);
            let buffer = c.audio_capture(input).unwrap();
            c.buffer_release(buffer.range.buffer).unwrap();
            service.reclaim();
        }
        assert_eq!(c.audio_status(input).unwrap().dropped_frames, 0);
    }
    fn pcm(client: &Client, value: f32) -> BufferRange {
        let id = client.buffer_create(480 * 8).unwrap();
        let bytes: Vec<u8> = (0..960).flat_map(|_| value.to_le_bytes()).collect();
        client.buffer_write(id, 0, &bytes).unwrap();
        client.buffer_seal(id).unwrap();
        BufferRange { buffer: id, offset: 0, length: bytes.len() as u32 }
    }

    #[test]
    fn two_stream_mix_controls_and_drain_are_independent() {
        let service = MediaService::deterministic();
        let c = service.register(Default::default(), Limits::default()).unwrap();
        let mut fake = FakeBackend::default();
        refresh(&service.shared, &mut fake);
        let config = AudioStreamConfig { format: AudioFormat::STEREO_48K, ..Default::default() };
        let a = c.audio_open(OUTPUT, config).unwrap();
        let b = c.audio_open(OUTPUT, config).unwrap();
        control_step(&service.shared, &mut fake);
        let mut processor = Processor::new();
        processor.step(&service.shared);
        let mut out = [0; 480 * 8];
        for _ in 0..2 { fake.output.as_mut().unwrap().playback(&mut out, config.format, c.clock_ns()); }
        let first = pcm(&c, 0.25);
        let second = pcm(&c, -0.125);
        for _ in 0..4 { c.audio_enqueue(a, first).unwrap(); }
        for _ in 0..8 { c.audio_enqueue(b, second).unwrap(); }
        assert_eq!(c.audio_enqueue(b, second), Err(ErrorCode::WouldBlock));
        processor.step(&service.shared);
        fake.output.as_mut().unwrap().playback(&mut out, config.format, c.clock_ns());
        assert!(out.chunks_exact(4).all(|b| f32::from_le_bytes(b.try_into().unwrap()) == 0.125));
        c.audio_control(a, CONTROL_GAIN, 0.0).unwrap();
        processor.step(&service.shared);
        // One already committed device period still precedes the new gain.
        fake.output.as_mut().unwrap().playback(&mut out, config.format, c.clock_ns());
        fake.output.as_mut().unwrap().playback(&mut out, config.format, c.clock_ns());
        assert!(out.chunks_exact(4).all(|b| f32::from_le_bytes(b.try_into().unwrap()) == -0.125));
        c.audio_control(a, CONTROL_FINISH, 0.0).unwrap();
        for _ in 0..40 {
            processor.step(&service.shared);
            fake.output.as_mut().unwrap().playback(&mut out, config.format, c.clock_ns());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(c.audio_status(a).unwrap().state, FINISHED, "another stream's future device timestamp must not postpone this drain");
        assert_eq!(c.audio_status(b).unwrap().state, RUNNING);
    }

    #[test]
    fn blocked_open_and_close_never_own_the_control_handoff_or_reactivate_retired_handles() {
        use std::sync::mpsc::{sync_channel, SyncSender, Receiver};
        struct Blocked {
            entered: SyncSender<()>, proceed: Receiver<()>, closing: SyncSender<()>, close: Receiver<()>, open: bool,
        }
        impl DeviceBackend for Blocked {
            fn devices(&mut self) -> Result<Vec<AudioDeviceInfo>> { FakeBackend::default().devices() }
            fn permission(&mut self, _: bool) -> u32 { PERMISSION_GRANTED }
            fn open(&mut self, direction: u32, _: u64, _: DevicePort) -> Result<(AudioFormat, u64)> {
                self.entered.send(()).unwrap(); self.proceed.recv().unwrap(); self.open = true;
                Ok((AudioFormat::STEREO_48K, u64::from(direction)))
            }
            fn close(&mut self, _: u32) {
                if std::mem::take(&mut self.open) { self.closing.send(()).unwrap(); self.close.recv().unwrap(); }
            }
        }
        let (entered, opened) = sync_channel(1); let (proceed, wait_open) = sync_channel(1);
        let (closing, close_entered) = sync_channel(1); let (close, wait_close) = sync_channel(1);
        let service = MediaService::start(Blocked { entered, proceed: wait_open, closing, close: wait_close, open: false });
        let c = service.register(Default::default(), Limits::default()).unwrap();
        let output = c.audio_open(OUTPUT, AudioStreamConfig { format: AudioFormat::STEREO_48K, ..Default::default() }).unwrap();
        opened.recv_timeout(Duration::from_secs(2)).unwrap();
        c.audio_control(output, CONTROL_STOP, 0.0).unwrap();
        assert_eq!(c.audio_status(output).unwrap().state, STOPPED);
        c.retire();
        for _ in 0..100 { service.begin_frame(); }
        assert_eq!(c.audio_status(output), Err(ErrorCode::StaleHandle));
        proceed.send(()).unwrap();
        close_entered.recv_timeout(Duration::from_secs(2)).unwrap();
        // Even callback quiescence/close being blocked cannot stop frame handoffs.
        let next = service.register(Default::default(), Limits::default()).unwrap();
        for _ in 0..100 { service.begin_frame(); next.charge(32).unwrap(); }
        assert!(next.alive());
        close.send(()).unwrap();
        next.retire();
        assert!(service.shutdown_and_wait(Duration::from_secs(2)));
    }
    #[test]
    fn duplex_progress_does_not_require_a_render_tick_and_stop_survives_saturation() {
        let service = MediaService::deterministic();
        let c = service.register(Default::default(), Limits::default()).unwrap();
        let mut fake = FakeBackend::default();
        let mut processor = Processor::new();
        refresh(&service.shared, &mut fake);
        let config = AudioStreamConfig { format: AudioFormat::STEREO_48K, ..Default::default() };
        let input = c.audio_open(INPUT, config).unwrap();
        let a = c.audio_open(OUTPUT, config).unwrap();
        let b = c.audio_open(OUTPUT, config).unwrap();
        control_step(&service.shared, &mut fake);
        processor.step(&service.shared);
        let bytes = vec![0; 480 * 8];
        for _ in 0..30 {
            fake.input.as_mut().unwrap().capture(&bytes, config.format, c.clock_ns());
            processor.step(&service.shared);
        }
        assert!(c.audio_status(input).unwrap().dropped_frames > 0);
        assert!(c.audio_status(a).unwrap().underrun_frames > 0);
        assert_eq!(c.audio_status(b).unwrap().state, RUNNING);
        c.audio_control(a, CONTROL_STOP, 0.0).unwrap();
        processor.step(&service.shared);
        assert_eq!(c.audio_status(a).unwrap().state, STOPPED);
        assert_eq!(c.audio_status(b).unwrap().state, RUNNING);
        c.retire();
        assert_eq!(c.audio_capture(input), Err(ErrorCode::StaleHandle));
        processor.step(&service.shared);
        control_step(&service.shared, &mut fake);
        assert!(fake.input.is_none() && fake.output.is_none());
    }
}
