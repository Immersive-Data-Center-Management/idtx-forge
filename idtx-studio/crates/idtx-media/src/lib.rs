//! Provider-neutral media services with bounded-progress critical-path handoffs.
//!
//! Construct at runtime bootstrap (before rendering). Devices, disposal and
//! transport live on control/I/O workers; PCM conversion/mixing has its own
//! executor. Critical-path calls perform one ownership attempt, bounded copies
//! and atomic publication only. Native callbacks never execute project code.

pub mod handoff;
mod buffer;
mod pcm;
mod audio;
mod transport;
#[cfg(feature = "native")]
mod native;
pub mod platform;
#[cfg(feature = "metrics")]
mod trace;

pub use idtx_behavior_abi::media as abi;
pub use idtx_behavior_abi::ErrorCode;
pub use audio::{DeviceBackend, DevicePort, FakeBackend};
pub use transport::HttpRequest;

use abi::*;
use handoff::{Queue, Slot};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub type Result<T> = std::result::Result<T, ErrorCode>;
const INDEX_BITS: u32 = 8;
const RETIRED: u64 = 1 << 63;
fn index(id: u64) -> usize { (id & 255) as usize }
fn identity(next: &AtomicU64, index: usize) -> Result<u64> {
    let id = next.fetch_add(1, Ordering::Relaxed);
    if id == 0 || id >= (RETIRED >> INDEX_BITS) { return Err(ErrorCode::SizeLimit); }
    Ok((id << INDEX_BITS) | index as u64)
}

/// Clamp-only service configuration. These defaults are hard ceilings, including
/// on desktop. Hardware release validation may tighten them further.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub inputs: usize,
    pub outputs: usize,
    pub owner_buffers: usize,
    pub frame_ops: usize,
    pub frame_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self { Self { inputs: MAX_INPUTS, outputs: MAX_OUTPUTS,
        owner_buffers: MAX_OWNER_BUFFERS, frame_ops: MAX_FRAME_OPS, frame_bytes: MAX_FRAME_BYTES } }
}

struct OwnerSlot {
    access: Slot<()>,
    id: AtomicU64,
    buffers: AtomicUsize,
    buffer_limit: AtomicUsize,
    frame_ops: AtomicUsize,
    control_ops: AtomicUsize,
    frame_bytes: AtomicUsize,
    pub worker_enabled: AtomicBool,
    worker_state: AtomicU64,
    revision: AtomicU64,
    to_worker: Queue<ProcessingMessage>,
    to_frame: Queue<ProcessingMessage>,
    policy: Slot<Option<Arc<idtx_net_guard::NetworkPolicy>>>,
}

pub(crate) struct Shared {
    next: AtomicU64,
    epoch: Instant,
    shutdown: AtomicBool,
    shutdown_complete: AtomicBool,
    suspended: AtomicBool,
    owners: Box<[OwnerSlot]>,
    buffers: buffer::Buffers,
    audio: audio::Audio,
    transport: transport::Transport,
    frame_ops: AtomicUsize,
    control_ops: AtomicUsize,
    frame_bytes: AtomicUsize,
    frame_native_ns: AtomicU64,
    frame_callback_ns: AtomicU64,
    frame_rejections: AtomicU64,
    #[cfg(feature = "metrics")]
    trace: trace::TraceQueue,
}

impl Shared {
    fn new() -> Self {
        Self {
            next: AtomicU64::new(1), epoch: Instant::now(), shutdown: AtomicBool::new(false),
            shutdown_complete: AtomicBool::new(false),
            suspended: AtomicBool::new(false),
            owners: (0..MAX_OWNERS).map(|_| OwnerSlot {
                access: Slot::new(()),
                id: AtomicU64::new(0), buffers: AtomicUsize::new(0),
                buffer_limit: AtomicUsize::new(MAX_OWNER_BUFFERS),
                frame_ops: AtomicUsize::new(0), frame_bytes: AtomicUsize::new(0),
                control_ops: AtomicUsize::new(0),
                worker_enabled: AtomicBool::new(false), worker_state: AtomicU64::new(0),
                revision: AtomicU64::new(0), to_worker: Queue::new(MAX_CONTROL_MESSAGES),
                to_frame: Queue::new(MAX_CONTROL_MESSAGES), policy: Slot::new(None),
            }).collect(),
            buffers: buffer::Buffers::new(), audio: audio::Audio::new(),
            transport: transport::Transport::new(), frame_ops: AtomicUsize::new(0),
            control_ops: AtomicUsize::new(0),
            frame_bytes: AtomicUsize::new(0), frame_native_ns: AtomicU64::new(0),
            frame_callback_ns: AtomicU64::new(0),
            frame_rejections: AtomicU64::new(0),
            #[cfg(feature = "metrics")]
            trace: trace::TraceQueue::new(),
        }
    }
    fn owner_slot(&self, id: u64) -> Option<&OwnerSlot> {
        self.owners.get(index(id)).filter(|s| id != 0 && (s.id.load(Ordering::Acquire) & !RETIRED) == id)
    }
    fn owner_alive(&self, id: u64) -> bool {
        self.owner_slot(id).is_some_and(|s| s.id.load(Ordering::Acquire) == id)
    }
    fn notify(&self, owner: u64) {
        if let Some(s) = self.owner_slot(owner) { s.revision.fetch_add(1, Ordering::Release); }
    }
    fn now(&self) -> u64 { self.epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64 }
    fn create_buffer(&self, owner: u64, length: usize, limit: usize) -> Result<u64> {
        self.provision_buffer(owner, length, limit, None)
    }
    fn create_filled(&self, owner: u64, bytes: &[u8], limit: usize) -> Result<u64> {
        self.provision_buffer(owner, bytes.len(), limit, Some(bytes))
    }
    fn provision_buffer(&self, owner: u64, length: usize, limit: usize, contents: Option<&[u8]>) -> Result<u64> {
        let slot = self.owner_slot(owner).ok_or(ErrorCode::StaleHandle)?;
        let _access = slot.access.try_get().ok_or(ErrorCode::WouldBlock)?;
        if slot.id.load(Ordering::Acquire) != owner { return Err(ErrorCode::StaleHandle); }
        if slot.buffers.fetch_add(1, Ordering::Relaxed) >= limit.min(slot.buffer_limit.load(Ordering::Relaxed)).min(MAX_OWNER_BUFFERS) {
            slot.buffers.fetch_sub(1, Ordering::Relaxed);
            return Err(ErrorCode::SizeLimit);
        }
        let result = if let Some(bytes) = contents { self.buffers.create_filled(owner, bytes, &self.next) }
            else { self.buffers.create(owner, length, &self.next) };
        if result.is_err() { slot.buffers.fetch_sub(1, Ordering::Relaxed); }
        result
    }
}

/// Lightweight, clonable access to a shared runtime. Dropping it never joins a
/// thread. The process-global service survives scene travel; owners do not.
#[derive(Clone)]
pub struct MediaService { shared: Arc<Shared> }
impl MediaService {
    /// The one device/session manager for the process. Call during bootstrap.
    pub fn global() -> Self {
        static SERVICE: OnceLock<MediaService> = OnceLock::new();
        SERVICE.get_or_init(|| {
            #[cfg(feature = "native")]
            { Self::start(native::NativeBackend::new()) }
            #[cfg(not(feature = "native"))]
            { Self::start(audio::UnavailableBackend) }
        }).clone()
    }
    pub fn start(backend: impl DeviceBackend) -> Self {
        let service = Self { shared: Arc::new(Shared::new()) };
        let shared = service.shared.clone();
        std::thread::Builder::new().name("idtx-media-control".into()).spawn(move || {
            audio::control_loop(shared, backend);
        }).expect("media control executor");
        let shared = service.shared.clone();
        std::thread::Builder::new().name("idtx-audio-mix".into()).spawn(move || {
            audio::processing_loop(shared);
        }).expect("audio processing executor");
        transport::start_workers(&service.shared);
        service
    }
    /// Deterministic service with explicit worker steps; it never claims hardware.
    pub fn deterministic() -> Self { Self { shared: Arc::new(Shared::new()) } }
    pub fn register(&self, policy: idtx_net_guard::NetworkPolicy, limits: Limits) -> Result<Client> {
        self.register_shared(Arc::new(policy), limits)
    }
    /// Allocation-free registration using an immutable policy prepared at load.
    pub fn register_shared(&self, policy: Arc<idtx_net_guard::NetworkPolicy>, limits: Limits) -> Result<Client> {
        for (i, slot) in self.shared.owners.iter().enumerate() {
            let Some(_access) = slot.access.try_get() else { continue };
            let id = identity(&self.shared.next, i)?;
            if slot.id.compare_exchange(0, u64::MAX, Ordering::AcqRel, Ordering::Relaxed).is_err() { continue; }
            *slot.policy.try_get().expect("unpublished owner") = Some(policy);
            slot.worker_enabled.store(false, Ordering::Release);
            slot.buffer_limit.store(limits.owner_buffers.min(MAX_OWNER_BUFFERS), Ordering::Relaxed);
            slot.worker_state.store((id & !255) | u64::from(STOPPED), Ordering::Release);
            slot.id.store(id, Ordering::Release);
            return Ok(Client { shared: self.shared.clone(), owner: id, worker: false, limits });
        }
        Err(ErrorCode::SizeLimit)
    }
    pub fn begin_frame(&self) {
        self.shared.frame_ops.store(0, Ordering::Relaxed);
        self.shared.control_ops.store(0, Ordering::Relaxed);
        self.shared.frame_bytes.store(0, Ordering::Relaxed);
        self.shared.frame_native_ns.store(0, Ordering::Relaxed);
        self.shared.frame_callback_ns.store(0, Ordering::Relaxed);
        self.shared.frame_rejections.store(0, Ordering::Relaxed);
        for slot in &self.shared.owners {
            slot.frame_ops.store(0, Ordering::Relaxed);
            slot.control_ops.store(0, Ordering::Relaxed);
            slot.frame_bytes.store(0, Ordering::Relaxed);
        }
    }
    pub fn metrics(&self) -> HandoffMetrics {
        HandoffMetrics {
            operations: self.shared.frame_ops.load(Ordering::Relaxed) + self.shared.control_ops.load(Ordering::Relaxed),
            bytes: self.shared.frame_bytes.load(Ordering::Relaxed),
            native_ns: self.shared.frame_native_ns.load(Ordering::Relaxed)
                .saturating_add(self.shared.frame_callback_ns.load(Ordering::Relaxed)),
            rejected: self.shared.frame_rejections.load(Ordering::Relaxed),
        }
    }
    /// Platform pause/focus loss: publication only; cleanup is worker-owned.
    /// Resume permits *new* opens, never restarts an interrupted stream.
    pub fn suspend(&self, suspended: bool) {
        platform::set_suspended(suspended);
        self.shared.suspended.store(suspended, Ordering::Release);
        if suspended { self.shared.audio.interrupt_all(); }
    }
    /// Does not join. Final process shutdown may wait after the render loop ends.
    pub fn shutdown(&self) { self.shared.shutdown.store(true, Ordering::Release); }
    /// Final process shutdown only, AFTER rendering has stopped. Scene travel,
    /// stop and destructors use retirement and never call this waiting method.
    pub fn shutdown_and_wait(&self, timeout: Duration) -> bool {
        self.shutdown();
        let start = Instant::now();
        while !self.shared.shutdown_complete.load(Ordering::Acquire) && start.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.shared.shutdown_complete.load(Ordering::Acquire)
    }
    pub fn reclaim(&self) { reclaim(&self.shared); }

    pub fn record_callback_ns(&self, ns: u64) { self.shared.frame_callback_ns.fetch_add(ns, Ordering::Relaxed); }

    /// One scope per adapter frame, across every session/behavior. Reset at the
    /// end so input-dispatch imports occurring before render are also accounted.
    pub fn frame_scope(&self) -> MediaFrame {
        MediaFrame { service: self.clone(), start: Instant::now() }
    }

    pub fn record_external_frame(&self, elapsed_ns: u64) {
        #[cfg(feature = "metrics")]
        {
            let now = Instant::now();
            let start = now.checked_sub(Duration::from_nanos(elapsed_ns)).unwrap_or(now);
            self.shared.trace.record(start, self.shared.now(), self.metrics());
        }
        #[cfg(not(feature = "metrics"))]
        let _ = elapsed_ns;
        self.begin_frame();
    }

    /// Bootstrap-only diagnostic destination. Environment IDTX_AUDIO_TRACE takes
    /// precedence. The file and its buffered writer belong to the control worker.
    #[cfg(feature = "metrics")]
    pub fn configure_trace(path: std::path::PathBuf) { trace::configure(path); }
}

pub struct MediaFrame { service: MediaService, start: Instant }
impl Drop for MediaFrame {
    fn drop(&mut self) {
        self.service.record_external_frame(self.start.elapsed().as_nanos() as u64);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HandoffMetrics { pub operations: usize, pub bytes: usize, pub native_ns: u64, pub rejected: u64 }

/// No implicit destructor: the attachment explicitly retires its owner. Clones
/// used by workers never prolong a retired owner's authority.
#[derive(Clone)]
pub struct Client { shared: Arc<Shared>, owner: u64, worker: bool, limits: Limits }
impl Client {
    pub fn identity(&self) -> u64 { self.owner }
    pub fn alive(&self) -> bool { self.shared.owner_alive(self.owner) }
    pub fn worker(&self) -> Self { Self { worker: true, ..self.clone() } }
    pub fn retire(&self) {
        if let Some(slot) = self.shared.owner_slot(self.owner) {
            // The generation and retired bit change together. A delayed second
            // destructor cannot retire a newly registered owner in this slot.
            if slot.id.compare_exchange(self.owner, self.owner | RETIRED, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                self.shared.audio.output_epoch.fetch_add(1, Ordering::Release);
            }
        }
    }
    pub fn clock_ns(&self) -> u64 { self.shared.now() }
    pub fn revision(&self) -> u64 {
        self.shared.owner_slot(self.owner).map_or(0, |s| s.revision.load(Ordering::Acquire))
    }
    /// Called by host imports *before* reading guest memory or copying. A guard
    /// measures native time separately from WASM fuel; no logs on this path.
    pub fn charge(&self, bytes: usize) -> Result<()> {
        let _access = self.owner_guard()?;
        if bytes > MAX_COPY_BYTES { return Err(ErrorCode::SizeLimit); }
        let slot = self.shared.owner_slot(self.owner).ok_or(ErrorCode::StaleHandle)?;
        if !self.worker {
            let ops = self.shared.frame_ops.fetch_add(1, Ordering::Relaxed);
            let owner_ops = slot.frame_ops.fetch_add(1, Ordering::Relaxed);
            let byte_count = self.shared.frame_bytes.fetch_add(bytes, Ordering::Relaxed);
            let owner_bytes = slot.frame_bytes.fetch_add(bytes, Ordering::Relaxed);
            if ops >= self.limits.frame_ops.min(MAX_FRAME_OPS) || owner_ops >= MAX_OWNER_FRAME_OPS
                || byte_count.saturating_add(bytes) > self.limits.frame_bytes.min(MAX_FRAME_BYTES)
                || owner_bytes.saturating_add(bytes) > MAX_COPY_BYTES {
                self.shared.frame_rejections.fetch_add(1, Ordering::Relaxed);
                return Err(ErrorCode::WouldBlock);
            }
        }
        Ok(())
    }
    pub fn charge_control(&self) -> Result<()> {
        let _access = self.owner_guard()?;
        if self.worker { return Ok(()); }
        let slot = self.shared.owner_slot(self.owner).ok_or(ErrorCode::StaleHandle)?;
        if self.shared.control_ops.fetch_add(1, Ordering::Relaxed) >= MAX_FRAME_OPS
            || slot.control_ops.fetch_add(1, Ordering::Relaxed) >= MAX_OWNER_FRAME_OPS {
            self.shared.frame_rejections.fetch_add(1, Ordering::Relaxed);
            return Err(ErrorCode::WouldBlock);
        }
        Ok(())
    }
    pub fn import_guard(&self) -> ImportGuard<'_> {
        ImportGuard { client: self, start: (!self.worker).then(Instant::now) }
    }
    pub fn buffer_create(&self, length: usize) -> Result<u64> {
        self.shared.create_buffer(self.owner, length, self.limits.owner_buffers)
    }
    pub fn buffer_info(&self, id: u64) -> Result<BufferInfo> { let _access = self.owner_guard()?; self.shared.buffers.info(self.owner, id) }
    pub fn buffer_read(&self, range: BufferRange, out: &mut [u8]) -> Result<()> {
        let _access = self.owner_guard()?;
        if out.len() > MAX_COPY_BYTES { return Err(ErrorCode::SizeLimit); }
        self.shared.buffers.read(self.owner, range, out, false)
    }
    pub fn buffer_write(&self, id: u64, offset: usize, data: &[u8]) -> Result<()> {
        let _access = self.owner_guard()?;
        if data.len() > MAX_COPY_BYTES { return Err(ErrorCode::SizeLimit); }
        self.shared.buffers.write(self.owner, id, offset, data)
    }
    pub fn buffer_seal(&self, id: u64) -> Result<()> { let _access = self.owner_guard()?; self.shared.buffers.seal(self.owner, id) }
    pub fn buffer_retain(&self, range: BufferRange) -> Result<()> { let _access = self.owner_guard()?; self.shared.buffers.retain(self.owner, range, false) }
    pub fn buffer_release(&self, id: u64) -> Result<()> { let _access = self.owner_guard()?; self.shared.buffers.release(self.owner, id, false) }
    fn check(&self) -> Result<()> { if self.alive() { Ok(()) } else { Err(ErrorCode::StaleHandle) } }
    fn owner_guard(&self) -> Result<handoff::Guard<'_, ()>> {
        let slot = self.shared.owners.get(index(self.owner)).ok_or(ErrorCode::StaleHandle)?;
        let access = slot.access.try_get().ok_or(ErrorCode::WouldBlock)?;
        self.check()?;
        Ok(access)
    }

    pub fn processing_start(&self, enabled: bool) -> Result<()> {
        let _access = self.owner_guard()?;
        let slot = self.shared.owner_slot(self.owner).ok_or(ErrorCode::StaleHandle)?;
        if enabled && slot.worker_state.load(Ordering::Acquire) as u8 == FAILED as u8 { return Err(ErrorCode::Unsupported); }
        slot.worker_enabled.store(enabled, Ordering::Release);
        Ok(())
    }
    pub fn processing_enabled(&self) -> bool {
        self.shared.owner_slot(self.owner).is_some_and(|s| self.alive() && s.worker_enabled.load(Ordering::Acquire)
            && s.worker_state.load(Ordering::Acquire) as u8 == RUNNING as u8)
    }
    pub fn processing_state(&self) -> Result<u32> {
        let _access = self.owner_guard()?;
        Ok((self.shared.owner_slot(self.owner).ok_or(ErrorCode::StaleHandle)?.worker_state.load(Ordering::Acquire) & 255) as u32)
    }
    pub fn set_processing_state(&self, state: u32) {
        if let Some(s) = self.shared.owner_slot(self.owner) {
            let previous = s.worker_state.load(Ordering::Acquire);
            if previous & !255 == self.owner & !255 {
                let _ = s.worker_state.compare_exchange(previous, (self.owner & !255) | u64::from(state), Ordering::Release, Ordering::Relaxed);
                self.shared.notify(self.owner);
            }
        }
    }
    pub fn processing_send(&self, message: ProcessingMessage) -> Result<()> {
        let _access = self.owner_guard()?;
        if message.range.buffer == 0 && (message.range.offset != 0 || message.range.length != 0) { return Err(ErrorCode::InvalidArgument); }
        let s = self.shared.owner_slot(self.owner).ok_or(ErrorCode::StaleHandle)?;
        if message.range.buffer != 0 { self.shared.buffers.retain(self.owner, message.range, true)?; }
        let queue = if self.worker { &s.to_frame } else { &s.to_worker };
        if !queue.push(message) {
            if message.range.buffer != 0 { let _ = self.shared.buffers.release(self.owner, message.range.buffer, true); }
            return Err(ErrorCode::WouldBlock);
        }
        self.shared.notify(self.owner);
        Ok(())
    }
    pub fn processing_receive(&self) -> Result<ProcessingMessage> {
        let _access = self.owner_guard()?;
        let s = self.shared.owner_slot(self.owner).ok_or(ErrorCode::StaleHandle)?;
        let queue = if self.worker { &s.to_worker } else { &s.to_frame };
        queue.pop_with(|msg| if msg.range.buffer == 0 { Ok(()) }
            else { self.shared.buffers.receive(self.owner, msg.range.buffer) })?.ok_or(ErrorCode::WouldBlock)
    }
}

pub struct ImportGuard<'a> { client: &'a Client, start: Option<Instant> }
impl Drop for ImportGuard<'_> {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            self.client.shared.frame_native_ns.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
    }
}

fn reclaim(shared: &Shared) {
    shared.buffers.reclaim(shared);
    for slot in &shared.owners {
        let tagged = slot.id.load(Ordering::Acquire);
        if tagged == 0 || tagged == u64::MAX || tagged & RETIRED == 0 { continue; }
        let Some(_access) = slot.access.try_get() else { continue };
        if slot.id.load(Ordering::Acquire) != tagged { continue; }
        let id = tagged & !RETIRED;
        // Each sweep has a fixed bound, including cancellation while media queues
        // are full. A stalled worker cannot force the frame thread to participate.
        for _ in 0..MAX_CONTROL_MESSAGES {
            for message in [slot.to_worker.pop(), slot.to_frame.pop()].into_iter().flatten() {
                if message.range.buffer != 0 { let _ = shared.buffers.release(id, message.range.buffer, true); }
            }
        }
        if slot.buffers.load(Ordering::Acquire) == 0 && !shared.audio.has_owner(id)
            && !shared.transport.has_owner(id)
            && !matches!((slot.worker_state.load(Ordering::Acquire) & 255) as u32, ACCEPTED | RUNNING) {
            if let Some(mut policy) = slot.policy.try_get() {
                *policy = None; // allocations destroyed here, on the worker
                slot.id.store(0, Ordering::Release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn buffers_are_bounded_immutable_while_retained_and_generation_scoped() {
        let service = MediaService::deterministic();
        let a = service.register(Default::default(), Limits::default()).unwrap();
        let b = service.register(Default::default(), Limits::default()).unwrap();
        let id = a.buffer_create(8).unwrap();
        let range = BufferRange { buffer: id, offset: 0, length: 8 };
        a.buffer_write(id, 0, b"abcdefgh").unwrap();
        assert_eq!(b.buffer_info(id), Err(ErrorCode::StaleHandle));
        assert_eq!(a.processing_send(ProcessingMessage { range, ..Default::default() }), Err(ErrorCode::ReadOnly));
        a.buffer_seal(id).unwrap();
        assert_eq!(a.buffer_write(id, 0, b"x"), Err(ErrorCode::ReadOnly));
        a.processing_send(ProcessingMessage { range, ..Default::default() }).unwrap();
        a.buffer_release(id).unwrap();
        assert_eq!(a.buffer_release(id), Err(ErrorCode::StaleHandle));
        service.reclaim();
        let received = a.worker().processing_receive().unwrap();
        let mut bytes = [0; 8];
        a.buffer_read(received.range, &mut bytes).unwrap();
        assert_eq!(&bytes, b"abcdefgh");
        a.retire();
        assert_eq!(a.buffer_info(id), Err(ErrorCode::StaleHandle));
        service.reclaim();
        let c = service.register(Default::default(), Limits::default()).unwrap();
        let fresh = c.buffer_create(8).unwrap();
        assert_ne!(id, fresh);
        c.buffer_read(BufferRange { buffer: fresh, ..range }, &mut bytes).unwrap();
        assert_eq!(bytes, [0; 8]);
    }
    #[test]
    fn per_frame_limits_do_not_apply_to_the_independent_worker() {
        let service = MediaService::deterministic();
        let client = service.register(Default::default(), Limits::default()).unwrap();
        for _ in 0..MAX_OWNER_FRAME_OPS { assert!(client.charge(0).is_ok()); }
        assert!(matches!(client.charge(0), Err(ErrorCode::WouldBlock)));
        assert!(client.worker().charge(MAX_COPY_BYTES).is_ok());
        service.begin_frame();
        assert!(client.charge(1).is_ok());
        client.retire();
        assert!(matches!(client.worker().charge(0), Err(ErrorCode::StaleHandle)));
    }

    #[test]
    fn queued_buffer_retention_is_reclaimed_and_late_retirement_cannot_hit_a_new_owner() {
        let service = MediaService::deterministic();
        let old = service.register(Default::default(), Limits::default()).unwrap();
        let id = old.buffer_create(16).unwrap();
        old.buffer_seal(id).unwrap();
        old.processing_send(ProcessingMessage { range: BufferRange { buffer: id, offset: 0, length: 16 }, ..Default::default() }).unwrap();
        old.buffer_release(id).unwrap();
        old.retire(); service.reclaim(); service.reclaim();
        let new = service.register(Default::default(), Limits::default()).unwrap();
        assert_eq!(index(new.identity()), index(old.identity()));
        old.retire(); old.set_processing_state(FAILED);
        assert!(new.alive());
        assert_eq!(new.processing_state().unwrap(), STOPPED);
        for _ in 0..MAX_OWNER_BUFFERS { new.buffer_create(1).unwrap(); }
        assert_eq!(new.buffer_create(1), Err(ErrorCode::SizeLimit));
    }
}
