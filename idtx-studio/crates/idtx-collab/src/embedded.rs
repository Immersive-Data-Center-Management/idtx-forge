//! Bounded per-operation flow control for the embedded profile.
//! Editor commit-cycle accounting remains in `client::CommitGate`.
use crate::{
    journal::{Operation, Outcome},
    proto::{self, BaseMessage, base_message},
};
use prost::Message as _;
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

pub const MAX_PENDING: usize = 256;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_FRAME: usize = 1024 * 1024;

/// A terminal result for one admitted embedded mutation. `Applied` means its
/// canonical echo has been applied to the client replica. The scene owner must
/// still finish normal projection/hydration before returning a usable handle.
#[derive(Debug, Clone)]
pub struct MutationResult {
    pub request_id: u64,
    pub server_seq: u64,
    /// Canonical server path, retained even when local application later fails.
    pub prim_path: Option<String>,
    pub status: MutationStatus,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MutationStatus {
    Applied,
    Partial {
        failed: Vec<proto::AttributeError>,
    },
    Rejected {
        reason: String,
    },
    /// Definitely not sent. It is safe for the caller to make a fresh request.
    Cancelled,
    /// May have reached Core. Query the receipt; do not replay automatically.
    Indeterminate {
        reason: String,
    },
}

/// Additive metadata decoded alongside the legacy protobuf model. Keeping it
/// separate preserves source compatibility for existing `BaseMessage` literals.
#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct EnvelopeMetadata {
    #[prost(string, tag = "19")]
    pub origin_membership_id: String,
    #[prost(string, tag = "20")]
    pub epoch: String,
}

struct Pending {
    request: BaseMessage,
    bytes: usize,
    sent: Option<Instant>,
    echoes: usize,
    applied: usize,
    canonical_path: Option<String>,
    echoed_attributes: std::collections::BTreeSet<String>,
    ack: Option<(u64, MutationStatus)>,
}

pub(crate) struct EmbeddedOperations {
    membership: String,
    epoch: String,
    pending: BTreeMap<u64, Pending>,
    outbound: VecDeque<u64>,
    results: VecDeque<MutationResult>,
    evidence: VecDeque<Operation>,
    evidence_bytes: usize,
    bytes: usize,
}

impl EmbeddedOperations {
    pub fn new(membership: String) -> Self {
        Self {
            membership,
            epoch: String::new(),
            pending: BTreeMap::new(),
            outbound: VecDeque::new(),
            results: VecDeque::new(),
            evidence: VecDeque::new(),
            evidence_bytes: 0,
            bytes: 0,
        }
    }
    pub fn set_epoch(&mut self, membership: &str, epoch: &str) {
        if self.membership == membership {
            self.epoch = epoch.to_owned();
        }
    }
    pub fn admit(&mut self, request: BaseMessage) -> bool {
        let bytes = request.encoded_len() + 256;
        if self.membership.is_empty()
            || self.epoch.is_empty()
            || request.request_id == 0
            || self.pending.len() + self.results.len() + self.evidence.len() >= MAX_PENDING
            || bytes > MAX_FRAME
            || self
                .bytes
                .saturating_add(self.evidence_bytes)
                .saturating_add(bytes)
                > MAX_BYTES
        {
            return false;
        }
        let id = request.request_id;
        if self.pending.contains_key(&id) {
            return false;
        }
        self.bytes += bytes;
        self.pending.insert(
            id,
            Pending {
                request,
                bytes,
                sent: None,
                echoes: 0,
                applied: 0,
                canonical_path: None,
                echoed_attributes: Default::default(),
                ack: None,
            },
        );
        self.outbound.push_back(id);
        true
    }
    pub fn next_outbound(&mut self) -> Option<BaseMessage> {
        let id = self.outbound.pop_front()?;
        let pending = self.pending.get_mut(&id)?;
        // Mark before I/O: partial writes have an unknown remote outcome.
        pending.sent = Some(Instant::now());
        Some(pending.request.clone())
    }
    pub fn owns(&self, id: u64, metadata: &EnvelopeMetadata) -> bool {
        id != 0
            && metadata.origin_membership_id == self.membership
            && !self.epoch.is_empty()
            && metadata.epoch == self.epoch
            && self.pending.contains_key(&id)
    }
    /// Inspect only this membership's results. Peer counters and request-zero
    /// snapshot frames can never complete our tickets.
    pub fn observe(&mut self, frame: &BaseMessage, metadata: &EnvelopeMetadata) -> bool {
        if !self.owns(frame.request_id, metadata) {
            return false;
        }
        let pending = self
            .pending
            .get_mut(&frame.request_id)
            .expect("owned pending operation");
        let Some(payload) = &frame.payload else {
            return false;
        };
        match payload {
            base_message::Payload::Ack(ack) => {
                let status = if ack.ok {
                    MutationStatus::Applied
                } else {
                    MutationStatus::Rejected {
                        reason: ack.error.chars().take(4096).collect(),
                    }
                };
                pending.ack = Some((frame.server_seq, status));
                true
            }
            base_message::Payload::SetPrimAttributesAck(ack) => {
                let Some(base_message::Payload::SetPrimAttributes(request)) =
                    &pending.request.payload
                else {
                    return false;
                };
                let mut names = std::collections::BTreeSet::new();
                if ack.encoded_len() > 64 * 1024
                    || ack.prim_path != request.prim_path
                    || ack.failed.iter().any(|failure| {
                        !request
                            .attributes
                            .iter()
                            .any(|attribute| attribute.name == failure.name)
                            || !names.insert(&failure.name)
                            || failure.reason == 0
                            || proto::AttributeFailureReason::try_from(failure.reason).is_err()
                    })
                {
                    pending.ack = Some((
                        frame.server_seq,
                        MutationStatus::Indeterminate {
                            reason: "malformed attribute result".into(),
                        },
                    ));
                    return true;
                }
                let status = if ack.failed.is_empty() {
                    MutationStatus::Applied
                } else {
                    MutationStatus::Partial {
                        failed: ack.failed.clone(),
                    }
                };
                pending.ack = Some((frame.server_seq, status));
                true
            }
            base_message::Payload::CreatePrimBroadcast(create) => {
                if !matches!(
                    pending.request.payload,
                    Some(base_message::Payload::CreatePrim(_))
                ) {
                    return false;
                }
                pending.canonical_path = Some(format!(
                    "{}/{}",
                    create.parent_path.trim_end_matches('/'),
                    create.prim_name
                ));
                pending.echoes += 1;
                false
            }
            base_message::Payload::XformBroadcast(transform) => {
                if let Some(update) = &transform.update {
                    pending.canonical_path = Some(update.prim_path.clone());
                    pending.echoes += 1;
                }
                false
            }
            base_message::Payload::SetPrimActiveBroadcast(active) => {
                pending.canonical_path = Some(active.prim_path.clone());
                pending.echoes += 1;
                false
            }
            base_message::Payload::SetPrimAttributesBroadcast(attributes) => {
                let Some(base_message::Payload::SetPrimAttributes(request)) =
                    &pending.request.payload
                else {
                    return false;
                };
                if request.prim_path != attributes.prim_path {
                    return false;
                }
                pending.echoed_attributes.extend(
                    attributes
                        .attributes
                        .iter()
                        .map(|attribute| attribute.name.clone()),
                );
                pending.canonical_path = Some(attributes.prim_path.clone());
                pending.echoes += 1;
                false
            }
            _ => false,
        }
    }
    pub fn applied(&mut self, request_id: u64, membership: &str, epoch: &str) {
        if membership == self.membership
            && epoch == self.epoch
            && let Some(pending) = self.pending.get_mut(&request_id)
        {
            pending.applied += 1;
        }
    }
    pub fn progress(&mut self, applied_seq: u64) {
        let mut complete = Vec::new();
        for (&id, pending) in &self.pending {
            if let Some((seq, status)) = &pending.ack {
                let all_failed = matches!((&pending.request.payload, status),
                    (Some(base_message::Payload::SetPrimAttributes(request)), MutationStatus::Partial { failed })
                    if failed.len() == request.attributes.len());
                let no_echo_needed = all_failed
                    || matches!(
                        &pending.request.payload,
                        Some(base_message::Payload::SetPrimActive(_))
                    );
                let attribute_coverage = if let Some(base_message::Payload::SetPrimAttributes(
                    request,
                )) = &pending.request.payload
                {
                    request.attributes.iter().all(|attribute| pending.echoed_attributes.contains(&attribute.name)
                        || matches!(status, MutationStatus::Partial { failed } if failed.iter().any(|error| error.name == attribute.name)))
                } else {
                    true
                };
                if matches!(
                    status,
                    MutationStatus::Rejected { .. } | MutationStatus::Indeterminate { .. }
                ) || (*seq <= applied_seq
                    && attribute_coverage
                    && pending.applied == pending.echoes
                    && (pending.echoes > 0 || no_echo_needed))
                {
                    complete.push((id, *seq, status.clone()));
                    continue;
                }
            }
            if pending
                .sent
                .is_some_and(|sent| sent.elapsed() >= Duration::from_secs(10))
            {
                complete.push((
                    id,
                    pending.ack.as_ref().map_or(0, |(seq, _)| *seq),
                    MutationStatus::Indeterminate {
                        reason: "canonical echo, acknowledgment or local application timed out"
                            .into(),
                    },
                ));
            }
        }
        for (id, seq, status) in complete {
            self.finish(id, seq, status);
        }
    }
    fn finish(&mut self, id: u64, seq: u64, status: MutationStatus) {
        let Some(pending) = self.pending.remove(&id) else {
            return;
        };
        self.bytes = self.bytes.saturating_sub(pending.bytes);
        let fallback = match &pending.request.payload {
            Some(base_message::Payload::XformUpdate(request)) => Some(request.prim_path.clone()),
            Some(base_message::Payload::SetPrimActive(request)) => Some(request.prim_path.clone()),
            Some(base_message::Payload::SetPrimAttributes(request)) => {
                Some(request.prim_path.clone())
            }
            _ => None,
        };
        if matches!(status, MutationStatus::Indeterminate { .. }) {
            // Bounded recoverable evidence; callers can take it before tearing
            // down the domain. Uncertain operations are never queued again.
            self.evidence_bytes += pending.bytes;
            self.evidence.push_back(Operation {
                request: pending.request,
                outcome: Outcome::Indeterminate,
            });
        }
        self.results.push_back(MutationResult {
            request_id: id,
            server_seq: seq,
            prim_path: pending.canonical_path.or(fallback),
            status,
        });
    }
    pub fn drain_results(&mut self, applied_seq: u64) -> Vec<MutationResult> {
        self.progress(applied_seq);
        self.results.drain(..).collect()
    }
    pub fn disconnect(&mut self) {
        let terminal: Vec<_> = self
            .pending
            .iter()
            .map(|(&id, pending)| {
                (
                    id,
                    if pending.sent.is_some() {
                        MutationStatus::Indeterminate {
                            reason: "connection closed before confirmed application".into(),
                        }
                    } else {
                        MutationStatus::Cancelled
                    },
                )
            })
            .collect();
        for (id, status) in terminal {
            self.finish(id, 0, status);
        }
        self.outbound.clear();
        self.epoch.clear();
    }
    pub fn evidence(&self) -> Vec<Operation> {
        self.evidence
            .iter()
            .cloned()
            .chain(self.pending.values().map(|pending| Operation {
                request: pending.request.clone(),
                outcome: Outcome::Pending,
            }))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn operations() -> EmbeddedOperations {
        let mut operations = EmbeddedOperations::new("mine".into());
        operations.set_epoch("mine", "epoch-1");
        operations
    }
    fn metadata() -> EnvelopeMetadata {
        EnvelopeMetadata {
            origin_membership_id: "mine".into(),
            epoch: "epoch-1".into(),
        }
    }
    fn active(id: u64) -> BaseMessage {
        BaseMessage {
            session_id: Some("session".into()),
            request_id: id,
            server_seq: 0,
            payload: Some(base_message::Payload::SetPrimActive(
                proto::SetPrimActiveRequest {
                    session_id: "session".into(),
                    prim_path: "/World/A".into(),
                    active: true,
                },
            )),
        }
    }
    fn ack(id: u64, seq: u64) -> BaseMessage {
        BaseMessage {
            request_id: id,
            server_seq: seq,
            payload: Some(base_message::Payload::Ack(proto::Ack {
                ref_id: String::new(),
                ok: true,
                error: String::new(),
            })),
            ..Default::default()
        }
    }

    #[test]
    fn ten_thousand_accepted_edits_release_capacity_without_publishing() {
        let mut operations = operations();
        for id in 1..=10_000 {
            assert!(operations.admit(active(id)));
            assert_eq!(operations.next_outbound().unwrap().request_id, id);
            assert!(operations.observe(&ack(id, 0), &metadata()));
            let result = operations.drain_results(0);
            assert_eq!(result.len(), 1);
            assert_eq!(result[0].status, MutationStatus::Applied);
            assert_eq!(operations.bytes, 0);
            assert!(operations.pending.is_empty());
            assert!(operations.evidence.is_empty());
        }
    }

    #[test]
    fn sent_unknown_and_unsent_cancelled_are_never_replayed() {
        let mut operations = operations();
        assert!(operations.admit(active(1)));
        assert!(operations.admit(active(2)));
        operations.next_outbound().unwrap();
        operations.disconnect();
        let results = operations.drain_results(0);
        assert!(matches!(
            results[0].status,
            MutationStatus::Indeterminate { .. }
        ));
        assert_eq!(results[1].status, MutationStatus::Cancelled);
        assert_eq!(operations.evidence().len(), 1);
        operations.set_epoch("mine", "epoch-1");
        assert!(operations.next_outbound().is_none());
    }

    #[test]
    fn an_undrained_callback_queue_and_unknown_evidence_both_bound_admission() {
        let mut operations = operations();
        for id in 1..=MAX_PENDING as u64 {
            assert!(operations.admit(active(id)));
            operations.next_outbound().unwrap();
            operations.observe(&ack(id, 0), &metadata());
            operations.progress(0);
        }
        assert!(!operations.admit(active(999)));
        assert_eq!(operations.drain_results(0).len(), MAX_PENDING);
        for id in 1000..1000 + MAX_PENDING as u64 {
            assert!(operations.admit(active(id)));
            operations.next_outbound().unwrap();
        }
        operations.disconnect();
        operations.drain_results(0);
        operations.set_epoch("mine", "epoch-1");
        assert!(
            !operations.admit(active(2000)),
            "unresolved evidence must remain bounded"
        );
    }

    #[test]
    fn identical_peer_counters_and_previous_epochs_cannot_complete_tickets() {
        let mut operations = operations();
        operations.admit(active(1));
        operations.next_outbound();
        assert!(!operations.observe(
            &ack(1, 0),
            &EnvelopeMetadata {
                origin_membership_id: "peer".into(),
                epoch: "epoch-1".into()
            }
        ));
        assert!(!operations.observe(
            &ack(1, 0),
            &EnvelopeMetadata {
                origin_membership_id: "mine".into(),
                epoch: "old".into()
            }
        ));
        assert!(!operations.observe(&ack(0, 0), &metadata()));
        assert!(operations.drain_results(0).is_empty());
        assert!(operations.observe(&ack(1, 0), &metadata()));
        assert_eq!(operations.drain_results(0).len(), 1);
    }
}
