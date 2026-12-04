//! One bounded project-processing executor, separate from native PCM mixing and
//! I/O. It owns every worker Store; a frame-owned Store is never moved or entered.
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use idtx_media::{Client, handoff::Slot, abi::*};
use crate::{CompiledModule, HostState, Limits, Capabilities};

pub(crate) struct Spec {
    pub module: Arc<CompiledModule>,
    pub client: Client,
    pub context: Option<Arc<str>>,
    pub limits: Limits,
}
struct Worker {
    client: Client,
    store: wasmtime::Store<HostState>,
    hook: wasmtime::TypedFunc<(), ()>,
}
pub(crate) struct Workers { pending: Box<[Slot<Option<Spec>>]> }

impl Workers {
    /// Bootstrap eagerly with the host, not from a frame-side SDK call.
    pub fn global() -> Arc<Self> {
        static WORKERS: OnceLock<Arc<Workers>> = OnceLock::new();
        WORKERS.get_or_init(|| {
            let workers = Arc::new(Self { pending: (0..MAX_OWNERS).map(|_| Slot::new(None)).collect() });
            let shared = workers.clone();
            std::thread::Builder::new().name("idtx-project-media".into()).spawn(move || shared.run())
                .expect("isolated media executor");
            workers
        }).clone()
    }
    pub fn prepare(&self, spec: Spec) -> Result<(), idtx_behavior_abi::ErrorCode> {
        let index = (spec.client.identity() & 255) as usize;
        let Some(mut slot) = self.pending[index].try_get() else { return Err(idtx_behavior_abi::ErrorCode::WouldBlock) };
        if slot.is_some() { return Err(idtx_behavior_abi::ErrorCode::WouldBlock); }
        spec.client.set_processing_state(ACCEPTED);
        *slot = Some(spec);
        Ok(())
    }
    fn build(spec: Spec) -> Result<Worker, crate::ModuleError> {
        let mut state = HostState::new(Capabilities {
            audio_input: spec.module.manifest.capabilities.audio_input,
            audio_output: spec.module.manifest.capabilities.audio_output,
            net: spec.module.manifest.capabilities.net,
            ..Capabilities::default()
        }, idtx_behavior_abi::Entity::NULL,
            wasmtime::StoreLimitsBuilder::new().memory_size(spec.module.manifest.memory_cap(spec.limits.memory_cap).min(4 * 1024 * 1024)).build());
        state.media = Some(spec.client.worker());
        state.media_worker = true;
        state.behavior_context = spec.context;
        state.delta_seconds = 0.01;
        let limits = Limits { startup_fuel: spec.limits.startup_fuel.min(1_000_000),
            startup_budget: spec.limits.startup_budget.min(Duration::from_millis(20)), ..spec.limits };
        let (mut store, instance) = spec.module.instantiate(spec.module.module.engine(), state, limits)?;
        let hook = instance.get_typed_func::<(), ()>(&mut store, "_idtx_on_media")?;
        Ok(Worker { client: spec.client, store, hook })
    }
    fn run(&self) {
        let mut workers: Vec<Option<Worker>> = (0..MAX_OWNERS).map(|_| None).collect();
        let mut round = 0;
        loop {
            let start = Instant::now();
            let mut fuel = 500_000u64;
            let mut prepared = false;
            for offset in 0..MAX_OWNERS {
                let i = (round + offset) % MAX_OWNERS;
                if let Some(worker) = &workers[i] && !worker.client.alive() {
                    worker.client.set_processing_state(STOPPED);
                    workers[i] = None;
                }
                if !prepared && start.elapsed() < Duration::from_millis(2)
                    && let Some(spec) = self.pending[i].try_get().and_then(|mut s| s.take()) {
                    prepared = true;
                    let client = spec.client.clone();
                    if client.alive() {
                        match Self::build(spec) {
                            Ok(worker) => { client.set_processing_state(RUNNING); workers[i] = Some(worker); }
                            Err(_) => client.set_processing_state(FAILED),
                        }
                    } else { client.set_processing_state(STOPPED); }
                }
                if fuel == 0 || start.elapsed() >= Duration::from_millis(2) { continue; }
                let Some(worker) = &mut workers[i] else { continue };
                if !worker.client.processing_enabled() { continue; }
                let allowance = fuel.min(100_000);
                if worker.store.set_fuel(allowance).is_err() { continue; }
                worker.store.set_epoch_deadline(2);
                // No WorldScope, scene backend, GPU queue or live frame state.
                let result = worker.hook.call(&mut worker.store, ());
                fuel = fuel.saturating_sub(allowance - worker.store.get_fuel().unwrap_or(0));
                if result.is_err() {
                    worker.client.set_processing_state(FAILED);
                    let _ = worker.client.processing_start(false);
                }
            }
            round = (round + 1) % MAX_OWNERS;
            // Skip missed periods instead of replaying an audio backlog.
            std::thread::park_timeout(Duration::from_millis(10).saturating_sub(start.elapsed()).max(Duration::from_millis(1)));
        }
    }
}
