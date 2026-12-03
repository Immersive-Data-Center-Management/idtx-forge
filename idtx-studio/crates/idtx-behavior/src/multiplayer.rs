//! Per-behavior lifecycle requests/results. No networking or live USD access.
//!
//! Admission reserves space for the eventual bounded response. The reservation
//! survives draining, so a slow network cannot admit an unbounded request stream.
//! Tickets are process-unique and looked up only in the originating store.

use crate::work::{QueueBudget, Reservation};
use idtx_behavior_abi::{
    ErrorCode, MAX_MULTIPLAYER_REQUEST_BYTES, MAX_MULTIPLAYER_REQUESTS,
    MAX_MULTIPLAYER_RESULT_BYTES, MultiplayerResult,
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    CollaborativeEdit,
    #[default]
    CollaborativeRuntime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Persistence {
    Persistent,
    Ephemeral,
}

/// Native typed command deserialized after guest byte/memory bounds checks.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum MultiplayerOp {
    ListStages {
        server: String,
        page: u32,
        page_size: u32,
    },
    CreateStage {
        server: String,
        name: String,
    },
    ListSessions {
        server: String,
        page: u32,
        page_size: u32,
        #[serde(default)]
        mode: SessionMode,
    },
    CreateSession {
        server: String,
        stage_id: String,
        mode: SessionMode,
        persistence: Persistence,
    },
    Session {
        server: String,
        session_id: String,
        #[serde(default)]
        mode: SessionMode,
    },
    Join {
        server: String,
        session_id: String,
        mount_path: String,
        #[serde(default)]
        mode: SessionMode,
    },
    Leave,
    ActivatePresence {
        player: u64,
    },
    DeactivatePresence,
    Participants,
    Reconnect,
    Avatars {
        enabled: bool,
    },
    SceneSpawn {
        parent: u64,
        type_name: String,
        transform: [f32; 16],
    },
    SceneTransform {
        target: u64,
        transform: [f32; 16],
    },
    ScenePayload {
        parent: u64,
        asset: String,
        transform: [f32; 16],
    },
    SceneApplyApi {
        target: u64,
        schema: String,
    },
    SceneActive {
        target: u64,
        active: bool,
    },
}

impl MultiplayerOp {
    #[must_use]
    pub fn is_scene_edit(&self) -> bool {
        matches!(
            self,
            Self::SceneSpawn { .. } | Self::ScenePayload { .. } | Self::SceneApplyApi { .. }
                | Self::SceneTransform { .. } | Self::SceneActive { .. }
        )
    }
    /// URL selection is still subject to the host network/auth policy.
    #[must_use]
    pub fn server(&self) -> Option<&str> {
        match self {
            Self::ListStages { server, .. }
            | Self::CreateStage { server, .. }
            | Self::ListSessions { server, .. }
            | Self::CreateSession { server, .. }
            | Self::Session { server, .. }
            | Self::Join { server, .. } => Some(server),
            _ => None,
        }
    }

    fn valid(&self) -> bool {
        fn text(value: &str, max: usize) -> bool {
            !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
        }
        fn matrix(values: &[f32; 16]) -> bool {
            values.iter().all(|v| v.is_finite())
                && values[3] == 0.0
                && values[7] == 0.0
                && values[11] == 0.0
                && values[15] == 1.0
        }
        if self.server().is_some_and(|s| !text(s, 2048)) {
            return false;
        }
        match self {
            Self::ListStages {
                page_size, page, ..
            }
            | Self::ListSessions {
                page_size, page, ..
            } => (1..=64).contains(page_size) && page.checked_mul(*page_size).is_some(),
            Self::CreateStage { name, .. } => text(name, 256),
            Self::CreateSession { stage_id, .. } => text(stage_id, 256),
            Self::Session { session_id, .. } => text(session_id, 256),
            Self::Join {
                session_id,
                mount_path,
                ..
            } => {
                text(session_id, 256)
                    && text(mount_path, 2048)
                    && mount_path.starts_with('/')
                    && mount_path != "/"
            }
            Self::ActivatePresence { player } => *player != 0,
            Self::SceneSpawn {
                parent,
                type_name,
                transform,
            } => *parent != 0 && text(type_name, 64) && matrix(transform),
            Self::SceneTransform { target, transform } => *target != 0 && matrix(transform),
            Self::ScenePayload { parent, asset, transform } => *parent != 0 && text(asset, 4096) && matrix(transform),
            Self::SceneApplyApi { target, schema } => *target != 0 && text(schema, 256)
                && schema.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            Self::SceneActive { target, .. } => *target != 0,
            _ => true,
        }
    }
}

/// Drained by StudioSession after behavior hooks. Check ticket liveness again
/// before applying an async completion; detached/stopped owners lose all tickets.
#[derive(Debug)]
pub struct MultiplayerRequest {
    pub ticket: u64,
    pub op: MultiplayerOp,
    /// Host-captured grants. The destination router must enforce `stage_edit`
    /// for a local target and `multiplayer` for a shared target. Never guest data.
    pub capabilities: crate::Capabilities,
}

struct Record {
    result: MultiplayerResult,
    body: Vec<u8>,
    _reservation: Reservation,
}
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

pub(crate) struct MultiplayerQueue {
    pending: VecDeque<MultiplayerRequest>,
    records: BTreeMap<u64, Record>,
    budget: QueueBudget,
}

impl MultiplayerQueue {
    pub(crate) fn new(budget: QueueBudget) -> Self {
        Self {
            pending: VecDeque::new(),
            records: BTreeMap::new(),
            budget,
        }
    }

    pub(crate) fn post(
        &mut self,
        op: MultiplayerOp,
        capabilities: crate::Capabilities,
    ) -> Result<u64, ErrorCode> {
        if if op.is_scene_edit() {
            !capabilities.multiplayer && !capabilities.stage_edit
        } else {
            !capabilities.multiplayer
        } {
            return Err(ErrorCode::CapabilityDenied);
        }
        if !op.valid() || self.records.len() >= MAX_MULTIPLAYER_REQUESTS {
            return Err(ErrorCode::InvalidArgument);
        }
        let reservation = self.budget.reserve(
            MAX_MULTIPLAYER_REQUEST_BYTES
                + MAX_MULTIPLAYER_RESULT_BYTES
                + std::mem::size_of::<Record>()
                + std::mem::size_of::<MultiplayerRequest>(),
        )?;
        let ticket = NEXT_TICKET
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| ErrorCode::InvalidArgument)?;
        self.records.insert(
            ticket,
            Record {
                result: MultiplayerResult::default(),
                body: Vec::new(),
                _reservation: reservation,
            },
        );
        self.pending.push_back(MultiplayerRequest {
            ticket,
            op,
            capabilities,
        });
        Ok(ticket)
    }

    pub(crate) fn drain(&mut self) -> Vec<MultiplayerRequest> {
        self.pending.drain(..).collect()
    }
    pub(crate) fn has_pending(&self, ticket: u64) -> bool {
        self.records
            .get(&ticket)
            .is_some_and(|r| r.result.state == 0)
    }
    pub(crate) fn result(&self, ticket: u64) -> Option<(MultiplayerResult, &[u8])> {
        self.records
            .get(&ticket)
            .map(|r| (r.result, r.body.as_slice()))
    }
    pub(crate) fn consume(&mut self, ticket: u64) {
        if self
            .records
            .get(&ticket)
            .is_some_and(|r| r.result.state != 0)
        {
            self.records.remove(&ticket);
        }
    }

    pub(crate) fn finish(&mut self, ticket: u64, error: ErrorCode, body: &[u8]) -> bool {
        let Some(record) = self.records.get_mut(&ticket) else {
            return false;
        };
        if record.result.state != 0 {
            return false;
        }
        let (error, body) = if body.len() > MAX_MULTIPLAYER_RESULT_BYTES {
            (
                ErrorCode::InvalidArgument,
                br#"{"message":"multiplayer response exceeds bounded result size"}"#.as_slice(),
            )
        } else {
            (error, body)
        };
        record.body = body.to_vec();
        record.result = MultiplayerResult {
            state: if error.is_ok() { 1 } else { 2 },
            error: error.as_u32(),
            body_len: record.body.len() as u32,
            reserved: 0,
        };
        true
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.records.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn queue() -> MultiplayerQueue {
        MultiplayerQueue::new(QueueBudget::new(256, 2 * 1024 * 1024))
    }
    fn browse() -> MultiplayerOp {
        MultiplayerOp::ListStages {
            server: "http://localhost:8080".into(),
            page: 0,
            page_size: 32,
        }
    }

    #[test]
    fn draining_does_not_release_capacity_and_completion_is_one_shot() {
        let mut queue = queue();
        let first = queue.post(browse(), crate::Capabilities::all()).unwrap();
        for _ in 1..MAX_MULTIPLAYER_REQUESTS {
            queue.post(browse(), crate::Capabilities::all()).unwrap();
        }
        assert_eq!(queue.drain().len(), MAX_MULTIPLAYER_REQUESTS);
        assert!(queue.post(browse(), crate::Capabilities::all()).is_err());
        assert!(queue.finish(first, ErrorCode::Ok, b"{}"));
        assert!(!queue.finish(first, ErrorCode::Ok, b"{}"));
        assert!(queue.post(browse(), crate::Capabilities::all()).is_err());
        queue.consume(first);
        assert!(queue.post(browse(), crate::Capabilities::all()).is_ok());
    }

    #[test]
    fn owners_cannot_read_each_others_tickets_and_teardown_retires_them() {
        let mut a = queue();
        let b = queue();
        let ticket = a.post(browse(), crate::Capabilities::all()).unwrap();
        assert!(b.result(ticket).is_none());
        a.clear();
        assert!(!a.finish(ticket, ErrorCode::Ok, b"{}"));
        assert!(a.drain().is_empty());
    }

    #[test]
    fn malformed_modes_pages_and_mounts_are_rejected() {
        assert!(serde_json::from_str::<MultiplayerOp>(r#"{"operation":"create_session","server":"http://localhost","stage_id":"id","mode":"runtime","persistence":"persistent"}"#).is_err());
        let mut queue = queue();
        assert!(
            queue
                .post(
                    MultiplayerOp::ListStages {
                        server: "x".into(),
                        page: u32::MAX,
                        page_size: 64
                    },
                    crate::Capabilities::all()
                )
                .is_err()
        );
        assert!(
            queue
                .post(
                    MultiplayerOp::Join {
                        server: "x".into(),
                        session_id: "id".into(),
                        mount_path: "/".into(),
                        mode: SessionMode::CollaborativeRuntime
                    },
                    crate::Capabilities::all()
                )
                .is_err()
        );
    }

    #[test]
    fn scene_admission_carries_host_grants_and_cannot_forge_a_destination() {
        let mut queue = queue();
        let local = crate::Capabilities::from_tokens(["stage_edit"]);
        assert_eq!(
            queue.post(browse(), local),
            Err(ErrorCode::CapabilityDenied)
        );
        let ticket = queue
            .post(
                MultiplayerOp::SceneSpawn {
                    parent: 9,
                    type_name: "Cube".into(),
                    transform: glam::Mat4::IDENTITY.to_cols_array(),
                },
                local,
            )
            .unwrap();
        let requests = queue.drain();
        assert_eq!(requests[0].ticket, ticket);
        assert!(requests[0].capabilities.stage_edit);
        assert!(!requests[0].capabilities.multiplayer);
        assert!(
            serde_json::from_str::<MultiplayerOp>(
                r#"{"operation":"scene_active","target":9,"active":true,"domain":"local"}"#
            )
            .is_err()
        );
        assert!(
            queue
                .post(
                    MultiplayerOp::SceneTransform {
                        target: 9,
                        transform: [f32::NAN; 16]
                    },
                    local
                )
                .is_err()
        );
    }
}
