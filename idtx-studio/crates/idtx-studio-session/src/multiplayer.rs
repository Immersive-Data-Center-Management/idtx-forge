//! Behavior-driven embedded collaboration. HTTP and base preparation run on
//! bounded workers; ordered edits update a private retained payload replica.
use crate::{PlayState, StudioSession};
use crate::xr_controller_prefab::{PAWN_CAPSULE_HEIGHT_M, PAWN_CAPSULE_RADIUS_M, PAWN_EYE_HEIGHT_M};
use idtx_behavior::{
    abi::ErrorCode,
    multiplayer::{MultiplayerOp, MultiplayerRequest},
};
use idtx_collab::{
    client::{CollabClient, RemoteEditKind, RemoteWorldTransform},
    multiplayer::{
        CreateEmbeddedSessionRequest, CreateStageRequest, Membership, MultiplayerClient,
        PersistencePolicy,
    },
    session::SessionMode,
};
use idtx_usd::{EditTarget, PropertyValue, StageService, StructuralCommand, SyncAttribute, SyncAttributeValue};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[cfg(test)]
#[path = "multiplayer/tests.rs"]
mod tests;
#[cfg(test)]
#[path = "multiplayer/transform_tests.rs"]
mod transform_tests;
#[cfg(test)]
#[path = "multiplayer/asset_tests.rs"]
mod asset_tests;

#[path = "multiplayer/presence.rs"]
mod presence;
use presence::{PosePublisher, PoseReply};

static WORKERS: AtomicUsize = AtomicUsize::new(0);
struct Permit;
impl Drop for Permit {
    fn drop(&mut self) {
        WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
pub(crate) struct MultiplayerService {
    jobs: Vec<Job>,
    domain: Option<Domain>,
    joining: bool,
    joining_mount: Option<String>,
    leaving: Option<u64>,
}
struct ReadyEdit {
    ticket: u64,
    path: String,
    spawn: bool,
    wait_projection: bool,
}
impl std::fmt::Debug for MultiplayerService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MultiplayerService")
            .field("jobs", &self.jobs.len())
            .field("joined", &self.domain.is_some())
            .field("joining", &self.joining)
            .finish()
    }
}
struct Job {
    ticket: u64,
    receiver: mpsc::Receiver<Result<Reply, String>>,
    started: Instant,
    joining: bool,
    auth_revision: u64,
}
enum Reply {
    Json(Value),
    Joined(Box<Domain>),
}
struct Domain {
    core: MultiplayerClient,
    membership: Membership,
    replica: StageService,
    source_identifier: String,
    preparation: Option<crate::collab_prepare::Preparation>,
    socket: CollabClient,
    mount: String,
    ready_ticket: Option<u64>,
    join_started: Instant,
    player: Option<bevy_ecs::entity::Entity>,
    presence_ticket: Option<(u64, Instant)>,
    presence_ready: bool,
    incarnation: Option<u64>,
    generation: u64,
    sequence: u64,
    pose_publisher: PosePublisher,
    presence_error: Option<String>,
    peers: BTreeMap<String, Value>,
    avatars: BTreeMap<String, String>,
    avatars_enabled: bool,
    edits: BTreeMap<u64, (u64, bool)>,
    ready_edits: Vec<ReadyEdit>,
    error: Option<String>,
    release_on_drop: bool,
}
// Dropping membership never ends the shared session or publishes its source.
impl Drop for Domain {
    fn drop(&mut self) {
        if !self.release_on_drop {
            return;
        }
        let core = self.core.clone();
        let session = self.membership.session_id.clone();
        let member = self.membership.membership_id.clone();
        let _ = std::thread::Builder::new()
            .name("idtx-member-leave".into())
            .spawn(move || {
                let _ = core.leave(&session, &member);
            });
    }
}

fn bytes(value: Value) -> Vec<u8> {
    serde_json::to_vec(&value).unwrap_or_default()
}
fn finish(session: &mut StudioSession, ticket: u64, result: Result<Value, String>) {
    let (code, value) = match result {
        Ok(v) => (ErrorCode::Ok, v),
        Err(message) => (ErrorCode::InvalidArgument, json!({"message":message})),
    };
    session
        .behaviors
        .finish_multiplayer(ticket, code, &bytes(value));
}
fn mode(value: idtx_behavior::multiplayer::SessionMode) -> SessionMode {
    match value {
        idtx_behavior::multiplayer::SessionMode::CollaborativeEdit => {
            SessionMode::CollaborativeEdit
        }
        idtx_behavior::multiplayer::SessionMode::CollaborativeRuntime => {
            SessionMode::CollaborativeRuntime
        }
    }
}

impl StudioSession {
    pub(crate) fn pump_multiplayer(&mut self) {
        let mut service = std::mem::take(&mut self.multiplayer);
        service.tick(self);
        self.multiplayer = service;
    }
    pub(crate) fn complete_multiplayer_projection(&mut self) {
        let mut service = std::mem::take(&mut self.multiplayer);
        if let Some(domain) = service.domain.as_mut() {
            settle_edits(self, &mut domain.ready_edits);
            if let Some(ticket) = domain.ready_ticket {
                if let Some(error) = &domain.error {
                    finish(self, ticket, Err(error.clone()));
                    domain.ready_ticket = None;
                } else if domain.socket.is_synced() {
                    finish(
                        self,
                        ticket,
                        Ok(
                             json!({"state":"ready","session_id":domain.membership.session_id,"mode":domain.membership.mode,"mount_path":domain.mount,
                                 "meters_per_unit":domain.replica.metadata().meters_per_unit,"up_axis":domain.replica.metadata().up_axis}),
                        ),
                    );
                    domain.ready_ticket = None;
                }
            }
        }
        self.multiplayer = service;
    }
    pub(crate) fn fail_multiplayer_projection(&mut self, reason: &str) {
        let mut service = std::mem::take(&mut self.multiplayer);
        if let Some(domain) = service.domain.as_mut() {
            domain.error = Some(format!("remote projection failed: {reason}"));
            if let Some(ticket) = domain.ready_ticket.take() {
                finish(self, ticket, Err(reason.into()));
            }
            for edit in domain.ready_edits.drain(..) {
                finish(
                    self,
                    edit.ticket,
                    Err(format!("projection failed for {}: {reason}", edit.path)),
                );
            }
        }
        self.multiplayer = service;
    }
}

impl MultiplayerService {
    fn tick(&mut self, session: &mut StudioSession) {
        if session.play_state == PlayState::Authoring {
            self.detach(session);
            self.jobs.clear();
            self.joining = false;
            self.release_join_reservation(session);
            self.leaving = None;
            session.behaviors.clear_multiplayer_requests();
            return;
        }
        let mut index = 0;
        while index < self.jobs.len() {
            let job = &self.jobs[index];
            let result = match job.receiver.try_recv() {
                Ok(r) => Some(r),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("multiplayer worker stopped".into()))
                }
                Err(mpsc::TryRecvError::Empty)
                    if job.started.elapsed() > Duration::from_secs(120) =>
                {
                    Some(Err(
                        "multiplayer operation timed out; browse before retrying creation".into(),
                    ))
                }
                _ => None,
            };
            let Some(result) = result else {
                index += 1;
                continue;
            };
            let job = self.jobs.swap_remove(index);
            if self.leaving == Some(job.ticket) {
                self.leaving = None;
            }
            if job.joining {
                self.joining = false;
            }
            if job.auth_revision != idtx_auth::revision() {
                if job.joining {
                    self.release_join_reservation(session);
                }
                finish(
                    session,
                    job.ticket,
                    Err("credentials changed while the operation was pending".into()),
                );
                continue;
            }
            match result {
                Ok(Reply::Joined(mut domain)) => {
                    self.joining = false;
                    if !session.behaviors.has_pending_multiplayer(job.ticket) {
                        self.release_join_reservation(session);
                        continue;
                    }
                    let layer = domain.replica.metadata().root_identifier.clone();
                    match session.service.set_embedded_payload(
                        &domain.mount,
                        &layer,
                        &domain.membership.session.collaboration_root,
                    ) {
                        Ok(()) => {
                            session
                                .hydrator
                                .world_mut()
                                .init_resource::<idtx_behavior::domains::ProtectedDomains>();
                            let _ = session
                                .hydrator
                                .world_mut()
                                .resource_mut::<idtx_behavior::domains::ProtectedDomains>()
                                .protect(&domain.mount);
                            self.joining_mount = None;
                            domain.ready_ticket = Some(job.ticket);
                            self.domain = Some(*domain);
                        }
                        Err(e) => {
                            self.release_join_reservation(session);
                            finish(session, job.ticket, Err(e.to_string()));
                        }
                    }
                }
                Ok(Reply::Json(v)) => finish(session, job.ticket, Ok(v)),
                Err(e) => {
                    if job.joining {
                        self.release_join_reservation(session);
                    }
                    finish(session, job.ticket, Err(e));
                }
            }
        }
        if let Some(domain) = self.domain.as_mut() {
            domain.tick(session);
        }
        for request in session.behaviors.drain_multiplayer_requests() {
            let ticket = request.ticket;
            if let Err(e) = self.dispatch(session, request) {
                finish(session, ticket, Err(e));
            }
        }
    }

    fn detach(&mut self, session: &mut StudioSession) -> Option<Domain> {
        if let Some(domain) = self.domain.take() {
            let _ = domain.socket.send_presence(json!({"type":"presence.inactivate","incarnation":domain.incarnation,"generation":domain.generation}));
            for path in domain.avatars.values() {
                let _ = session.service.erase_session_prim(path);
            }
            let _ = session.service.set_embedded_payload(&domain.mount, "", "");
            if let Some(mut domains) = session
                .hydrator
                .world_mut()
                .get_resource_mut::<idtx_behavior::domains::ProtectedDomains>(
            ) {
                domains.unprotect(&domain.mount);
                for path in domain.avatars.values() {
                    domains.unprotect(path);
                }
            }
            if let Some(ticket) = domain.ready_ticket {
                finish(session, ticket, Err("join cancelled".into()));
            }
            if let Some((ticket, _)) = domain.presence_ticket {
                finish(session, ticket, Err("presence cancelled".into()));
            }
            for (ticket, _) in domain.edits.values() {
                finish(
                    session,
                    *ticket,
                    Err(
                        "session left before edit completion; remote outcome may be indeterminate"
                            .into(),
                    ),
                );
            }
            for edit in &domain.ready_edits {
                finish(
                    session,
                    edit.ticket,
                    Err("session left before local projection completed".into()),
                );
            }
            return Some(domain);
        }
        None
    }

    fn dispatch(
        &mut self,
        session: &mut StudioSession,
        request: MultiplayerRequest,
    ) -> Result<(), String> {
        let ticket = request.ticket;
        if self.leaving.is_some() {
            return Err("leave cleanup is still pending".into());
        }
        match &request.op {
            MultiplayerOp::SceneSpawn { .. }
            | MultiplayerOp::ScenePayload { .. }
            | MultiplayerOp::SceneApplyApi { .. }
            | MultiplayerOp::SceneTransform { .. }
            | MultiplayerOp::SceneActive { .. } => return self.scene_edit(session, request),
            MultiplayerOp::Reconnect => {
                if self.joining {
                    return Err("a join is already pending".into());
                }
                let domain = self
                    .domain
                    .as_ref()
                    .ok_or("no joined session to reconnect")?;
                let op = MultiplayerOp::Join {
                    server: domain.core.base_url().into(),
                    session_id: domain.membership.session_id.clone(),
                    mount_path: domain.mount.clone(),
                    mode: match domain.membership.mode {
                        SessionMode::CollaborativeEdit => {
                            idtx_behavior::multiplayer::SessionMode::CollaborativeEdit
                        }
                        _ => idtx_behavior::multiplayer::SessionMode::CollaborativeRuntime,
                    },
                };
                self.detach(session);
                return self.dispatch(
                    session,
                    MultiplayerRequest {
                        ticket,
                        op,
                        capabilities: request.capabilities,
                    },
                );
            }
            MultiplayerOp::Avatars { enabled } => {
                let domain = self.domain.as_mut().ok_or("no joined session")?;
                domain.avatars_enabled = *enabled;
                finish(session, ticket, Ok(json!({"enabled":enabled})));
                return Ok(());
            }
            MultiplayerOp::Leave => {
                let jobs = std::mem::take(&mut self.jobs);
                for job in &jobs {
                    finish(
                        session,
                        job.ticket,
                        Err("operation cancelled by leave".into()),
                    );
                }
                self.joining = false;
                self.release_join_reservation(session);
                let domain = self.detach(session);
                if domain.is_some() || !jobs.is_empty() {
                    let (sender, receiver) = mpsc::sync_channel(1);
                    std::thread::Builder::new().name("idtx-explicit-leave".into()).spawn(move || {
                        let result = (|| -> Result<Reply, String> {
                            if let Some(domain) = domain { release_membership(domain)?; }
                            // Retain cancelled preparation receivers. Successful
                            // logout must wait until every admitted membership
                            // has been released using the current credentials.
                            for job in jobs {
                                match job.receiver.recv_timeout(Duration::from_secs(110)) {
                                    Ok(Ok(Reply::Joined(domain))) => release_membership(*domain)?,
                                    Ok(Ok(Reply::Json(_))) => {},
                                    Ok(Err(error)) if job.joining => return Err(error),
                                    Ok(Err(_)) => {},
                                    Err(_) => return Err("cancelled preparation cleanup has not completed; credentials retained".into()),
                                }
                            }
                            Ok(Reply::Json(json!({"state":"left"})))
                        })();
                        let _ = sender.send(result);
                    }).map_err(|e| e.to_string())?;
                    self.leaving = Some(ticket);
                    self.jobs.push(Job {
                        ticket,
                        receiver,
                        started: Instant::now(),
                        joining: false,
                        auth_revision: idtx_auth::revision(),
                    });
                } else {
                    finish(session, ticket, Ok(json!({"state":"left"})));
                }
                return Ok(());
            }
            MultiplayerOp::ActivatePresence { player } => {
                let domain = self
                    .domain
                    .as_mut()
                    .ok_or("join a session before activating presence")?;
                if domain.presence_ticket.is_some() {
                    return Err("presence activation is already pending".into());
                }
                if !domain.socket.is_synced() || domain.ready_ticket.is_some() {
                    return Err("remote scene is not ready".into());
                }
                if domain.membership.mode != SessionMode::CollaborativeRuntime
                    || !domain.membership.permissions.presence_publish
                {
                    return Err("membership cannot publish runtime presence".into());
                }
                let entity = bevy_ecs::entity::Entity::from_bits(*player);
                if idtx_scene::resolve_owning_player_role(session.hydrator.world(), entity)
                    != idtx_scene::NetRole::Local
                {
                    return Err("presence source must be a locally controlled player".into());
                }
                let mount = mount_matrix(&mut session.service, &domain.mount)
                    .ok_or("missing mount transform")?;
                validate_presence_frame(mount)?;
                let incarnation = domain
                    .incarnation
                    .ok_or("Core presence descriptor has not arrived")?;
                domain.generation += 1;
                domain.sequence = 0;
                domain.pose_publisher = PosePublisher::default();
                domain.presence_error = None;
                if !domain.socket.send_presence(json!({"type":"presence.activate","request_id":ticket,"generation":domain.generation,"incarnation":incarnation})) { return Err("presence activation was not admitted".into()); }
                domain.player = Some(entity);
                domain.presence_ready = false;
                domain.presence_ticket = Some((ticket, Instant::now()));
                return Ok(());
            }
            MultiplayerOp::DeactivatePresence => {
                if let Some(domain) = self.domain.as_mut() {
                    domain.player = None;
                    domain.presence_ready = false;
                    domain.pose_publisher = PosePublisher::default();
                    domain.presence_error = None;
                    domain.socket.send_presence(json!({"type":"presence.inactivate","incarnation":domain.incarnation,"generation":domain.generation}));
                }
                finish(session, ticket, Ok(json!({"state":"inactive"})));
                return Ok(());
            }
            MultiplayerOp::Participants => {
                let domain = self.domain.as_ref().ok_or("no joined session")?;
                finish(
                    session,
                    ticket,
                    Ok(
                        json!({"participants":domain.peers.values().collect::<Vec<_>>(),
                            "connected":domain.socket.is_connected(),
                            "ready":domain.ready_ticket.is_none() && domain.socket.is_synced() && domain.error.is_none(),
                            "message":domain.error,
                            "presence":{
                                "state":if domain.presence_error.is_some() { "failed" }
                                    else if domain.presence_ticket.is_some() { "activating" }
                                    else if domain.presence_ready { domain.pose_publisher.state() } else { "inactive" },
                                "message":domain.presence_error.as_deref().or_else(|| domain.pose_publisher.message())
                            }}),
                    ),
                );
                return Ok(());
            }
            MultiplayerOp::Join { mount_path, .. } => {
                if self.domain.is_some() || self.joining {
                    return Err("only one embedded mount is supported; leave first".into());
                }
                if session.service.prim_at_path(mount_path).is_none() {
                    return Err("mount holder does not exist in this workspace".into());
                }
            }
            _ => {}
        }
        if self.jobs.len() >= 8 {
            return Err("multiplayer worker capacity reached".into());
        }
        let server = request.op.server().ok_or("operation needs a Core server")?;
        let requested =
            idtx_auth::AuthScopes::parse(&[server.to_owned()]).map_err(|e| e.to_string())?;
        if !session.auth_scopes.permits(&requested) {
            return Err("Core origin is outside the project auth_origins".into());
        }
        let core = MultiplayerClient::new(server, session.exec_network_policy.clone())
            .map_err(|e| e.to_string())?;
        WORKERS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 8).then_some(n + 1)
            })
            .map_err(|_| "process multiplayer worker capacity reached")?;
        let permit = Permit;
        let joining = matches!(request.op, MultiplayerOp::Join { .. });
        let policy = session.exec_network_policy.clone();
        let auth_revision = idtx_auth::revision();
        if let MultiplayerOp::Join { mount_path, .. } = &request.op {
            session
                .hydrator
                .world_mut()
                .init_resource::<idtx_behavior::domains::ProtectedDomains>();
            session
                .hydrator
                .world_mut()
                .resource_mut::<idtx_behavior::domains::ProtectedDomains>()
                .protect(mount_path)
                .map_err(|_| "invalid mount path")?;
            self.joining_mount = Some(mount_path.clone());
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("idtx-multiplayer".into())
            .spawn(move || {
                let _permit = permit;
                let result = control(core, policy, request.op, ticket, auth_revision);
                let _ = sender.send(result);
            })
            .map_err(|e| {
                self.release_join_reservation(session);
                e.to_string()
            })?;
        self.joining |= joining;
        self.jobs.push(Job {
            ticket,
            receiver,
            started: Instant::now(),
            joining,
            auth_revision,
        });
        Ok(())
    }
}

fn release_membership(mut domain: Domain) -> Result<(), String> {
    domain.release_on_drop = false;
    let core = domain.core.clone();
    let sid = domain.membership.session_id.clone();
    let member = domain.membership.membership_id.clone();
    drop(domain);
    core.leave(&sid, &member).map_err(|e| e.to_string())
}

impl MultiplayerService {
    fn release_join_reservation(&mut self, session: &mut StudioSession) {
        if let Some(mount) = self.joining_mount.take() {
            if let Some(mut domains) = session
                .hydrator
                .world_mut()
                .get_resource_mut::<idtx_behavior::domains::ProtectedDomains>(
            ) {
                domains.unprotect(&mount);
            }
        }
    }
}

fn control(
    core: MultiplayerClient,
    policy: idtx_net_guard::NetworkPolicy,
    op: MultiplayerOp,
    ticket: u64,
    auth_revision: u64,
) -> Result<Reply, String> {
    let result = (|| -> Result<Reply, Box<dyn std::error::Error>> {
        if idtx_auth::revision() != auth_revision {
            return Err("credentials changed before dispatch".into());
        }
        let value = match op {
            MultiplayerOp::ListStages {
                page, page_size, ..
            } => serde_json::to_value(core.list_stages(
                page as usize * page_size as usize,
                page_size as usize,
                "",
            )?)?,
            MultiplayerOp::CreateStage { name, .. } => {
                let key = format!(
                    "studio-{}-{}-{ticket}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_nanos()
                );
                serde_json::to_value(core.create_stage(&CreateStageRequest {
                    name,
                    idempotency_key: key,
                    acl: BTreeMap::new(),
                })?)?
            }
            MultiplayerOp::ListSessions {
                page,
                page_size,
                mode: selected,
                ..
            } => {
                let all = core.list_sessions(mode(selected))?;
                let total = all.len();
                let offset = page as usize * page_size as usize;
                let sessions: Vec<_> = all
                    .into_iter()
                    .skip(offset)
                    .take(page_size as usize)
                    .collect();
                json!({"sessions":sessions,"total":total,"next_offset":(offset + (page_size as usize) < total).then_some(offset + page_size as usize)})
            }
            MultiplayerOp::CreateSession {
                stage_id,
                mode: selected,
                persistence,
                ..
            } => serde_json::to_value(core.create_session(&CreateEmbeddedSessionRequest {
                stage_id,
                mode: mode(selected),
                persistence_policy: match persistence {
                    idtx_behavior::multiplayer::Persistence::Persistent => {
                        PersistencePolicy::PersistentWorkspace
                    }
                    idtx_behavior::multiplayer::Persistence::Ephemeral => {
                        PersistencePolicy::Ephemeral
                    }
                },
            })?)?,
            MultiplayerOp::Session {
                session_id,
                mode: selected,
                ..
            } => serde_json::to_value(core.session(&session_id, mode(selected))?)?,
            MultiplayerOp::Join {
                session_id,
                mount_path,
                mode: selected,
                ..
            } => {
                let selected = mode(selected);
                let membership = core.join(
                    &session_id,
                    selected,
                    selected == SessionMode::CollaborativeRuntime,
                )?;
                let prepared = (|| -> Result<_, Box<dyn std::error::Error>> {
                    if idtx_auth::revision() != auth_revision {
                        return Err("credentials changed during join".into());
                    }
                    let mut url = url::Url::parse(core.base_url())?;
                    {
                        let mut segments =
                            url.path_segments_mut().map_err(|()| "invalid Core URL")?;
                        segments.extend(["api", "v1", "download"]);
                        for part in membership.session.usd_file.split('/') {
                            segments.push(part);
                        }
                    }
                    let base = StageService::open_with_session(url.as_str(), "", true)?;
                    let replica = base.private_replica()?;
                    if idtx_auth::revision() != auth_revision {
                        return Err("credentials changed during preparation".into());
                    }
                    let socket = CollabClient::connect_shared_policy(
                        &core.websocket_url(&membership)?,
                        &session_id,
                        policy,
                    )?;
                    Ok((replica, socket, base.metadata().root_identifier.clone()))
                })();
                match prepared {
                    Ok((replica, socket, source_identifier)) => {
                        return Ok(Reply::Joined(Box::new(Domain {
                            core,
                            membership,
                            replica,
                            source_identifier,
                            preparation: None,
                            socket,
                            mount: mount_path,
                            ready_ticket: None,
                            join_started: Instant::now(),
                            player: None,
                            presence_ticket: None,
                            presence_ready: false,
                            incarnation: None,
                            generation: 0,
                            sequence: 0,
                            pose_publisher: PosePublisher::default(),
                            presence_error: None,
                            peers: BTreeMap::new(),
                            avatars: BTreeMap::new(),
                            avatars_enabled: true,
                            edits: BTreeMap::new(),
                            ready_edits: Vec::new(),
                            error: None,
                            release_on_drop: true,
                        })));
                    }
                    Err(e) => {
                        let _ = core.leave(&session_id, &membership.membership_id);
                        return Err(e);
                    }
                }
            }
            _ => return Err("unsupported worker operation".into()),
        };
        Ok(Reply::Json(value))
    })();
    result.map_err(|e| e.to_string())
}

impl MultiplayerService {
    fn scene_edit(
        &mut self,
        session: &mut StudioSession,
        request: MultiplayerRequest,
    ) -> Result<(), String> {
        let (bits, spawn) = match &request.op {
            MultiplayerOp::SceneSpawn { parent, .. } | MultiplayerOp::ScenePayload { parent, .. } => (*parent, true),
            MultiplayerOp::SceneTransform { target, .. }
            | MultiplayerOp::SceneApplyApi { target, .. }
            | MultiplayerOp::SceneActive { target, .. } => (*target, false),
            _ => return Err("not a scene edit".into()),
        };
        let entity = bevy_ecs::entity::Entity::from_bits(bits);
        let path = session
            .hydrator
            .world()
            .get::<idtx_scene::PrimNode>(entity)
            .map(|node| node.path.clone())
            .ok_or("stale or missing scene target")?;
        if self.joining_mount.as_ref().is_some_and(|mount| {
            path == *mount
                || path
                    .strip_prefix(mount)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        }) {
            return Err("shared target is still preparing; no local fallback is permitted".into());
        }
        let domain = self.domain.as_mut().filter(|domain| {
            path == domain.mount
                || path
                    .strip_prefix(&domain.mount)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        });
        if let Some(domain) = domain {
            if !request.capabilities.multiplayer || !domain.membership.permissions.edit {
                return Err("shared edit permission is required".into());
            }
            if domain.ready_ticket.is_some() || domain.error.is_some() || !domain.socket.is_synced()
            {
                return Err("shared target is not ready".into());
            }
            let remote = format!(
                "{}{}",
                domain.membership.session.collaboration_root,
                &path[domain.mount.len()..]
            );
            if !spawn && path == domain.mount {
                return Err("the shared root and mount placement are protected".into());
            }
            let operation = match request.op {
                MultiplayerOp::SceneSpawn { type_name, transform, .. } => domain.socket.send_create_prim_tracked(&remote, &type_name, Some(RemoteWorldTransform::Matrix(transform.map(f64::from)))),
                MultiplayerOp::ScenePayload { asset, transform, .. } => domain.socket.send_create_reference_tracked(&remote, &asset, true,
                    RemoteWorldTransform::Matrix(transform.map(f64::from))),
                MultiplayerOp::SceneApplyApi { schema, .. } => {
                    let buckets = domain.replica.api_schema_operations(&remote).map_err(|e| e.to_string())?;
                    use idtx_collab::proto::ApiSchemaListOpType;
                    let kind = if buckets.iter().any(|(kind, _)| *kind == ApiSchemaListOpType::Explicit as u32) {
                        ApiSchemaListOpType::Explicit
                    } else { ApiSchemaListOpType::Appended };
                    let mut schemas = buckets.into_iter().find(|(bucket, _)| *bucket == kind as u32).map_or_else(Vec::new, |(_, items)| items);
                    if !schemas.contains(&schema) { schemas.push(schema); }
                    domain.socket.send_api_schemas_tracked(&remote, vec![idtx_collab::proto::ApiSchemaListOperation { r#type: kind as i32, schemas }])
                }
                MultiplayerOp::SceneTransform { transform, .. } => domain.socket.send_transform_tracked(&remote, RemoteWorldTransform::Matrix(transform.map(f64::from))),
                MultiplayerOp::SceneActive { active, .. } => domain.socket.send_set_prim_active_tracked(&remote, active),
                _ => None,
            }.ok_or("shared edit was not admitted: unsupported operation, stale connection, or capacity reached")?;
            domain.edits.insert(operation, (request.ticket, spawn));
            return Ok(());
        }
        crate::scene_edit::submit(session, request)
    }
}

fn settle_edits(session: &mut StudioSession, edits: &mut Vec<ReadyEdit>) {
    #[cfg(feature = "physics")]
    if edits.iter().any(|edit| !edit.wait_projection) { session.reconcile_physics(); }
    let mut index = 0;
    while index < edits.len() {
        if edits[index].wait_projection {
            edits[index].wait_projection = false;
            index += 1;
            continue;
        }
        let edit = edits.swap_remove(index);
        if !session.behaviors.has_pending_multiplayer(edit.ticket) {
            continue;
        }
        if let Some(entity) = session.hydrator.entity_for_path(&edit.path)
            && let Some(status) = session.hydrator.world().get::<idtx_behavior::ecs::ColliderReadiness>(entity)
            && status.0.state == 3 {
            let error = status.0.error;
            finish(session, edit.ticket, Err(format!("collider reconciliation failed ({error}): {}", edit.path)));
            continue;
        }
        if edit.spawn {
            match session.hydrator.entity_for_path(&edit.path) {
                Some(entity) => finish(
                    session,
                    edit.ticket,
                    Ok(json!({"path":edit.path,"entity":entity.to_bits(),"state":"ready"})),
                ),
                None => finish(
                    session,
                    edit.ticket,
                    Err(format!(
                        "created prim is no longer locally usable: {}",
                        edit.path
                    )),
                ),
            }
        } else {
            finish(
                session,
                edit.ticket,
                Ok(json!({"path":edit.path,"state":"applied"})),
            );
        }
    }
}

impl Domain {
    fn tick(&mut self, session: &mut StudioSession) {
        let start = Instant::now();
        for _ in 0..16 {
            if start.elapsed() >= Duration::from_millis(2) {
                break;
            }
            let Some(mut edit) = self.socket.next_inbound() else {
                break;
            };
            // Resolve against the original Core stage, never the anonymous
            // private replica. Keep the prepared USD alive until its arc is owned
            // by the replica; preserve ordered application while loading.
            let _prepared = if let RemoteEditKind::CreateReference { reference_path, .. } = &mut edit.kind {
                let resolved = match crate::collab_prepare::resolve_reference(&self.source_identifier, reference_path) {
                    Ok(path) => path,
                    Err(error) => { self.error = Some(error.to_string()); self.socket.fail_inbound(); break; }
                };
                if self.preparation.as_ref().is_none_or(|job| job.path != resolved) {
                    match crate::collab_prepare::Preparation::start(&self.source_identifier, &resolved) {
                        Ok(job) => self.preparation = Some(job),
                        Err(error) => { self.error = Some(error.to_string()); self.socket.fail_inbound(); }
                    }
                    break;
                }
                let Some(result) = self.preparation.as_ref().and_then(|job| job.poll()) else { break; };
                self.preparation = None;
                match result {
                    Ok(stage) => {
                        let prim = resolved.split_once('<').map_or("", |(_, prim)| prim.trim_end_matches('>'));
                        if let Err(error) = stage.validate_embedded_asset(prim) {
                            self.error = Some(error.to_string()); self.socket.fail_inbound(); break;
                        }
                        *reference_path = resolved; Some(stage)
                    }
                    Err(error) => { self.error = Some(error.to_string()); self.socket.fail_inbound(); break; }
                }
            } else { None };
            match apply(&mut self.replica, &edit.prim_path, &edit.kind) {
                Ok(()) => {
                    self.socket.acknowledge_inbound(&edit);
                }
                Err(e) => {
                    self.socket.fail_inbound();
                    self.error = Some(e);
                    break;
                }
            }
        }
        for event in self.socket.drain_events() {
            if let idtx_collab::client::CollabEvent::Error { message, .. } = event {
                self.error = Some(message);
            }
        }
        for result in self.socket.drain_mutation_results() {
            let Some((ticket, spawn)) = self.edits.remove(&result.request_id) else {
                continue;
            };
            match result.status {
                idtx_collab::client::MutationStatus::Applied => {
                    if let Some(path) = result.prim_path.and_then(|path| {
                        path.strip_prefix(&self.membership.session.collaboration_root)
                            .map(|suffix| format!("{}{suffix}", self.mount))
                    }) {
                        self.ready_edits.push(ReadyEdit {
                            ticket,
                            path,
                            spawn,
                            wait_projection: true,
                        });
                    } else {
                        finish(
                            session,
                            ticket,
                            Err("Core result lacks a canonical in-domain path".into()),
                        );
                    }
                }
                other => finish(
                    session,
                    ticket,
                    Err(format!(
                        "shared edit result: {other:?}; canonical path: {:?}",
                        result.prim_path
                    )),
                ),
            }
        }
        if self.ready_ticket.is_some() && self.join_started.elapsed() > Duration::from_secs(120) {
            self.error =
                Some("initial replica synchronization timed out; leave or reconnect".into());
        }
        self.presence(session);
    }

    fn presence(&mut self, session: &mut StudioSession) {
        for event in self.socket.drain_presence() {
            if let Some(incarnation) = event
                .pointer("/presence/incarnation")
                .and_then(Value::as_u64)
            {
                self.incarnation = Some(incarnation);
            }
            match event.get("type").and_then(Value::as_str).unwrap_or("") {
                "presence.roster" => {
                    self.peers.clear();
                    if let Some(peers) = event.get("participants").and_then(Value::as_array) {
                        for peer in peers {
                            self.remember_peer(peer.clone());
                        }
                    }
                }
                "presence.pose" => self.remember_peer(event),
                "presence.result" => self.presence_result(session, &event, Instant::now()),
                _ => {}
            }
        }
        if let Some((ticket, started)) = self.presence_ticket {
            if started.elapsed() > Duration::from_secs(10) {
                self.presence_ticket = None;
                self.player = None;
                self.presence_ready = false;
                self.presence_error = Some("Presence activation timed out; the shared scene is still joined.".into());
                finish(session, ticket, Err("presence activation timed out".into()));
            }
        }
        if !self.socket.is_connected() {
            self.peers.clear();
            self.player = None;
            self.presence_ready = false;
        }
        if self.socket.is_synced()
            && self.presence_ready
            && self.pose_publisher.ready(Instant::now())
        {
            self.pose_publisher.defer(Instant::now());
            if let Some(player) = self.player {
                let local = session
                    .hydrator
                    .world()
                    .get::<idtx_scene::WorldTransform>(player)
                    .map(|x| x.matrix);
                let mount = mount_matrix(&mut session.service, &self.mount);
                if let (Some(player), Some(mount)) = (local, mount) {
                    let relative = mount.inverse() * player;
                    let (_, rotation, position) = relative.to_scale_rotation_translation();
                    if validate_presence_frame(mount).is_err()
                        || !rotation.is_finite()
                        || !position.is_finite()
                    {
                        self.player = None;
                        self.presence_ready = false;
                        self.presence_error = Some("Invalid presence coordinate frame.".into());
                        continue_presence_cleanup(self, session);
                        return;
                    }
                    self.sequence += 1;
                    // Current Core names the desktop presentation pose head.
                    // It is transient presence and never a scene mutation.
                    let request_id = PosePublisher::request_id(self.generation, self.sequence);
                    if self.socket.send_presence(json!({"type":"presence.pose","request_id":request_id,"incarnation":self.incarnation,"generation":self.generation,"sequence":self.sequence,"frame":"collaboration_root","nodes":{"head":{"position":position.to_array(),"rotation":rotation.normalize().to_array()}}})) {
                        self.pose_publisher.sent(request_id, self.sequence, Instant::now());
                    }
                }
            }
        }
        // Trusted local visuals: no peer module, camera or input is instantiated.
        let obsolete: Vec<_> = self
            .avatars
            .keys()
            .filter(|id| !self.avatars_enabled || !self.peers.contains_key(*id))
            .cloned()
            .collect();
        for id in obsolete {
            if let Some(path) = self.avatars.remove(&id) {
                let _ = session.service.erase_session_prim(&path);
                if let Some(mut domains) = session
                    .hydrator
                    .world_mut()
                    .get_resource_mut::<idtx_behavior::domains::ProtectedDomains>(
                ) {
                    domains.unprotect(&path);
                }
            }
        }
        if !self.avatars_enabled {
            return;
        }
        // Peer bodies use the local workspace's units/up axis. Only the head
        // position passes through the shared mount's coordinate conversion.
        let metadata = session.service.metadata();
        let units_per_metre = if metadata.meters_per_unit.is_finite() && metadata.meters_per_unit > 0.0 {
            (1.0 / metadata.meters_per_unit) as f32
        } else { 1.0 };
        let (axis, up) = if metadata.up_axis == "Z" {
            ("Z", glam::Vec3::Z)
        } else { ("Y", glam::Vec3::Y) };
        for (id, peer) in &self.peers {
            let Some(node) = peer.pointer("/nodes/head") else {
                continue;
            };
            let Some(position) = vector::<3>(node.get("position")) else {
                continue;
            };
            let Some(_) = vector::<4>(node.get("rotation")) else {
                continue;
            };
            let path = self.avatars.entry(id.clone()).or_insert_with(|| {
                format!(
                    "/__MultiplayerPeer_{}",
                    id.chars()
                        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                        .collect::<String>()
                )
            });
            if session.service.prim_at_path(path).is_none() {
                let Ok(prim) = session.service.define_session_prim(path, "Capsule") else {
                    continue;
                };
                for (name, value) in [
                    ("axis", PropertyValue::Token(axis.into())),
                    ("height", PropertyValue::F64(PAWN_CAPSULE_HEIGHT_M - 2.0 * PAWN_CAPSULE_RADIUS_M)),
                    ("radius", PropertyValue::F64(PAWN_CAPSULE_RADIUS_M)),
                ] {
                    let _ = session.service.author_targeted_property(prim, name, &value, &EditTarget::Session);
                }
                session
                    .hydrator
                    .world_mut()
                    .init_resource::<idtx_behavior::domains::ProtectedDomains>();
                let _ = session
                    .hydrator
                    .world_mut()
                    .resource_mut::<idtx_behavior::domains::ProtectedDomains>()
                    .protect(path);
            }
            if let Some(mount) = mount_matrix(&mut session.service, &self.mount) {
                // Match the stock player body's eye-to-centre offset. A capsule
                // is rotationally symmetric and stays upright during head tilt.
                let head = mount.transform_point3(glam::Vec3::from_array(position));
                let centre = head + up * ((PAWN_CAPSULE_HEIGHT_M / 2.0 - PAWN_EYE_HEIGHT_M) as f32 * units_per_metre);
                let matrix = glam::Mat4::from_scale_rotation_translation(
                    glam::Vec3::splat(units_per_metre),
                    glam::Quat::IDENTITY,
                    centre,
                ).to_cols_array().map(f64::from);
                let _ = session.service.author_session_transform(path, matrix);
            }
        }
    }
    fn presence_result(&mut self, session: &mut StudioSession, event: &Value, now: Instant) {
        let accepted = event.get("ok") == Some(&Value::Bool(true));
        if let Some((ticket, _)) = self.presence_ticket.filter(|(ticket, _)| {
            event.get("request_id").and_then(Value::as_u64) == Some(*ticket)
        }) {
            self.presence_ticket = None;
            self.presence_ready = accepted;
            if accepted {
                finish(session, ticket, Ok(json!({"state":"active"})));
            } else {
                self.player = None;
                let message = format!("presence rejected: {}", event.get("error").and_then(Value::as_str).unwrap_or("unknown_error"));
                self.presence_error = Some(message.clone());
                finish(session, ticket, Err(message));
            }
        } else if let PoseReply::Rejected(error) = self.pose_publisher.reply(event, now) {
            // Presence and authoritative scene replication have independent
            // failure domains. A dropped transient pose never poisons edits.
            self.presence_error = Some(format!("Presence unavailable: {error}"));
            self.player = None;
            self.presence_ready = false;
        }
    }

    fn remember_peer(&mut self, peer: Value) {
        if let Some(id) = peer.get("participant_id").and_then(Value::as_str) {
            if id != self.membership.membership_id
                && peer.pointer("/nodes/head").is_some()
                && self.peers.len() < 128
            {
                self.peers.insert(id.to_owned(), peer);
            }
        }
    }
}
fn mount_matrix(stage: &mut StageService, path: &str) -> Option<glam::Mat4> {
    let prim = stage.prim_at_path(path)?;
    let matrix = stage.get_world_transform_f64(prim).ok()?;
    Some(glam::Mat4::from_cols_array(&matrix.map(|v| v as f32)))
}
fn validate_presence_frame(matrix: glam::Mat4) -> Result<(), String> {
    let (scale, rotation, translation) = matrix.to_scale_rotation_translation();
    let rebuilt = glam::Mat4::from_scale_rotation_translation(scale, rotation, translation);
    if !matrix.is_finite()
        || !scale.is_finite()
        || scale.min_element() <= 0.0
        || (scale.max_element() - scale.min_element()) > scale.max_element() * 0.0001
        || matrix
            .to_cols_array()
            .iter()
            .zip(rebuilt.to_cols_array())
            .any(|(a, b)| (*a - b).abs() > 0.0001)
    {
        return Err("presence requires a rigid mount with positive uniform scale".into());
    }
    Ok(())
}
fn continue_presence_cleanup(domain: &mut Domain, _session: &mut StudioSession) {
    domain.socket.send_presence(json!({"type":"presence.inactivate","incarnation":domain.incarnation,"generation":domain.generation}));
}
fn vector<const N: usize>(value: Option<&Value>) -> Option<[f32; N]> {
    let values = value?.as_array()?;
    if values.len() != N {
        return None;
    }
    let mut result = [0.0; N];
    for (i, value) in values.iter().enumerate() {
        result[i] = value.as_f64()? as f32;
        if !result[i].is_finite() {
            return None;
        }
    }
    Some(result)
}

fn apply(stage: &mut StageService, path: &str, kind: &RemoteEditKind) -> Result<(), String> {
    if !path.is_empty() && path != "/World" && !path.starts_with("/World/") {
        return Err("Core operation escaped the negotiated collaboration root".into());
    }
    let before = if matches!(kind, RemoteEditKind::CreatePrim { .. } | RemoteEditKind::CreateReference { .. }) {
        Some(
            stage
                .root_prim_text(path)
                .map_err(|error| error.to_string())?,
        )
    } else {
        None
    };
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        match kind {
            RemoteEditKind::SnapshotComplete
            | RemoteEditKind::Acknowledged { .. }
            | RemoteEditKind::AttributesAcknowledged { .. } => {}
            RemoteEditKind::Invalid { reason } => return Err(reason.clone().into()),
            RemoteEditKind::LayerReloaded { .. } => {
                return Err("base changed: leave and rejoin to prepare a fresh replica".into());
            }
            RemoteEditKind::SetAttributes { attributes } => {
                apply_attributes(stage, path, attributes)?;
            }
            RemoteEditKind::SetApiSchemas { operations, replace } => {
                let operations = operations.iter().map(|op|
                    u32::try_from(op.r#type).map(|kind| (kind, op.schemas.clone())))
                    .collect::<Result<Vec<_>, _>>()?;
                stage.apply_sync_api_schemas(path, &operations, *replace)?;
            }
            RemoteEditKind::Matrix(matrix) => {
                let prim = stage.prim_at_path(path).ok_or("missing transform target")?;
                stage.apply_matrix_transform(prim, *matrix)?;
            }
            RemoteEditKind::Separate {
                translation,
                rotation_deg,
                scale,
            } => {
                let matrix = idtx_usd::usd_trs_matrix(idtx_usd::TransformValues {
                    translation: *translation,
                    rotation_xyz_degrees: *rotation_deg,
                    scale: *scale,
                })?;
                let prim = stage.prim_at_path(path).ok_or("missing transform target")?;
                stage.apply_matrix_transform(prim, matrix)?;
            }
            RemoteEditKind::CreatePrim {
                type_name,
                size,
                height,
                radius,
                axis,
                width,
                length,
                world,
                attributes: inline_attributes,
            } => {
                stage.reconcile_root_prim(path, type_name, "", false)?;
                let mut attributes = Vec::new();
                for (name, value) in [
                    ("size", size),
                    ("height", height),
                    ("radius", radius),
                    ("width", width),
                    ("length", length),
                ] {
                    if let Some(value) = value {
                        attributes.push(SyncAttribute {
                            name: name.into(),
                            type_name: "double".into(),
                            value: SyncAttributeValue {
                                doubles: vec![*value],
                                ..Default::default()
                            },
                        });
                    }
                }
                if let Some(axis) = axis {
                    attributes.push(SyncAttribute {
                        name: "axis".into(),
                        type_name: "token".into(),
                        value: SyncAttributeValue {
                            strings: vec![axis.clone()],
                            ..Default::default()
                        },
                    });
                }
                if !attributes.is_empty() {
                    stage.apply_sync_attributes(path, &attributes)?;
                }
                apply_attributes(stage, path, inline_attributes)?;
                transform(stage, path, world.as_ref())?;
            }
            RemoteEditKind::CreateReference { reference_path, as_payload, world, attributes } => {
                stage.reconcile_root_prim(path, "", reference_path, *as_payload)?;
                apply_attributes(stage, path, attributes)?;
                transform(stage, path, world.as_ref())?;
            }
            RemoteEditKind::SetActive { active } => {
                stage.apply_structural_command(&StructuralCommand::SetActive {
                    path: path.into(),
                    active: *active,
                })?;
                stage.project_topology()?;
            }
        }
        Ok(())
    })();
    if result.is_err() {
        if let Some(before) = before {
            stage
                .replace_root_prim_text(path, &before)
                .map_err(|error| error.to_string())?;
            stage
                .project_topology()
                .map_err(|error| error.to_string())?;
        }
    }
    result.map_err(|e| e.to_string())
}

fn apply_attributes(
    stage: &mut StageService,
    path: &str,
    attributes: &[idtx_collab::proto::PrimAttribute],
) -> Result<(), Box<dyn std::error::Error>> {
    if attributes.is_empty() { return Ok(()); }
    let decoded = attributes.iter().map(|attribute| {
        let value = attribute.value.as_ref().ok_or("missing attribute value")?;
        Ok(SyncAttribute {
            name: attribute.name.clone(),
            type_name: attribute.type_name.clone(),
            value: SyncAttributeValue {
                doubles: value.doubles.clone(),
                ints: value.ints.clone(),
                uints: value.uints.clone(),
                bools: value.bools.clone(),
                strings: value.strings.clone(),
                is_array: value.is_array,
            },
        })
    }).collect::<Result<Vec<_>, &str>>()?;
    stage.apply_sync_attributes(path, &decoded)?;
    Ok(())
}

fn transform(
    stage: &mut StageService,
    path: &str,
    value: Option<&RemoteWorldTransform>,
) -> Result<(), Box<dyn std::error::Error>> {
    let matrix = match value {
        None => return Ok(()),
        Some(RemoteWorldTransform::Matrix(m)) => *m,
        Some(RemoteWorldTransform::Separate {
            translation,
            rotation_deg,
            scale,
        }) => idtx_usd::usd_trs_matrix(idtx_usd::TransformValues {
            translation: *translation,
            rotation_xyz_degrees: *rotation_deg,
            scale: *scale,
        })?,
    };
    stage.apply_matrix_transform(
        stage.prim_at_path(path).ok_or("missing created prim")?,
        matrix,
    )?;
    Ok(())
}
