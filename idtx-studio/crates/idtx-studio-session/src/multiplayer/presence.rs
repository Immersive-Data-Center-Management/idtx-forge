//! Transient pose pacing. Wait for the previous result, then space the next
//! sample from that acknowledgement, so delayed delivery cannot create bursts.
use serde_json::Value;
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_millis(100);
const ACK_TIMEOUT: Duration = Duration::from_secs(2);
const MIN_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(2);

struct Pending { id: String, sequence: u64, sent: Instant }

#[derive(Clone, Copy)]
enum Notice { Throttled, Delayed }

pub(super) struct PosePublisher {
    pending: Option<Pending>,
    next: Instant,
    backoff: Duration,
    notice: Option<Notice>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PoseReply { Unrelated, Accepted, Throttled, Rejected(String) }

impl Default for PosePublisher {
    fn default() -> Self {
        Self { pending: None, next: Instant::now(), backoff: Duration::ZERO, notice: None }
    }
}

impl PosePublisher {
    pub fn ready(&mut self, now: Instant) -> bool {
        if self.pending.as_ref().is_some_and(|pending| now.saturating_duration_since(pending.sent) >= ACK_TIMEOUT) {
            self.pending = None;
            self.wait(now, Notice::Delayed);
        }
        self.pending.is_none() && now >= self.next
    }

    pub fn defer(&mut self, now: Instant) { self.next = now + INTERVAL; }

    pub fn request_id(generation: u64, sequence: u64) -> String {
        // Activation uses a numeric guest ticket. Pose strings cannot collide.
        format!("pose:{generation}:{sequence}")
    }

    pub fn sent(&mut self, id: String, sequence: u64, now: Instant) {
        self.pending = Some(Pending { id, sequence, sent: now });
        self.defer(now);
    }

    pub fn reply(&mut self, event: &Value, now: Instant) -> PoseReply {
        let Some(pending) = &self.pending else { return PoseReply::Unrelated; };
        let accepted = event.get("ok") == Some(&Value::Bool(true));
        let matched = match event.get("request_id") {
            Some(id) => id.as_str() == Some(pending.id.as_str()),
            // Older peers may omit correlation; successful pose replies still
            // identify their sequence. Pre-parse protocol denials have no id.
            None => !accepted || event.pointer("/result/sequence").and_then(Value::as_u64) == Some(pending.sequence),
        };
        if !matched { return PoseReply::Unrelated; }
        self.pending = None;
        if accepted {
            self.backoff = Duration::ZERO;
            self.notice = None;
            self.defer(now);
            PoseReply::Accepted
        } else {
            let error = event.get("error").and_then(Value::as_str).unwrap_or("unknown_error");
            if error == "rate_limited" {
                self.wait(now, Notice::Throttled);
                PoseReply::Throttled
            } else { PoseReply::Rejected(error.to_owned()) }
        }
    }

    fn wait(&mut self, now: Instant, notice: Notice) {
        self.backoff = self.backoff.saturating_mul(2).max(MIN_BACKOFF).min(MAX_BACKOFF);
        self.next = now + self.backoff;
        self.notice = Some(notice);
    }

    pub fn state(&self) -> &'static str {
        match self.notice { Some(Notice::Throttled) => "throttled", Some(Notice::Delayed) => "delayed", None => "active" }
    }

    pub fn message(&self) -> Option<&'static str> {
        match self.notice {
            Some(Notice::Throttled) => Some("Presence update rate limited; retrying automatically. Scene editing remains connected."),
            Some(Notice::Delayed) => Some("Presence acknowledgement delayed; waiting before sending a fresh pose."),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn delayed_delivery_never_sends_a_second_pose_until_ack_plus_interval() {
        let mut publisher = PosePublisher::default(); let now = Instant::now();
        assert!(publisher.ready(now));
        publisher.sent(PosePublisher::request_id(1, 1), 1, now);
        assert!(!publisher.ready(now + Duration::from_millis(900)));
        let received = now + Duration::from_secs(1);
        assert_eq!(publisher.reply(&json!({"request_id":"pose:1:1","ok":true}), received), PoseReply::Accepted);
        assert!(!publisher.ready(received + INTERVAL - Duration::from_nanos(1)));
        assert!(publisher.ready(received + INTERVAL));
    }

    #[test]
    fn rate_limit_backs_off_then_recovers_without_replaying_old_samples() {
        let mut publisher = PosePublisher::default(); let mut now = Instant::now();
        for (sequence, delay) in [(1, 250), (2, 500), (3, 1000), (4, 2000), (5, 2000)] {
            let id = PosePublisher::request_id(3, sequence);
            publisher.sent(id.clone(), sequence, now);
            assert_eq!(publisher.reply(&json!({"request_id":id,"ok":false,"error":"rate_limited"}), now), PoseReply::Throttled);
            assert_eq!(publisher.state(), "throttled");
            now += Duration::from_millis(delay);
            assert!(!publisher.ready(now - Duration::from_nanos(1)));
            assert!(publisher.ready(now));
        }
        publisher.sent(PosePublisher::request_id(3, 6), 6, now);
        assert_eq!(publisher.reply(&json!({"request_id":"pose:3:5","ok":true}), now), PoseReply::Unrelated);
        assert_eq!(publisher.reply(&json!({"request_id":"pose:3:6","ok":true}), now), PoseReply::Accepted);
        assert_eq!(publisher.message(), None);
    }

    #[test]
    fn lost_ack_and_old_generation_cannot_deadlock_or_resume_stale_presence() {
        let mut publisher = PosePublisher::default(); let now = Instant::now();
        publisher.sent(PosePublisher::request_id(1, 7), 7, now);
        assert!(!publisher.ready(now + ACK_TIMEOUT));
        let next = now + ACK_TIMEOUT + MIN_BACKOFF;
        assert!(publisher.ready(next));
        publisher.sent(PosePublisher::request_id(2, 1), 1, next);
        assert_eq!(publisher.reply(&json!({"request_id":"pose:1:7","ok":true}), next), PoseReply::Unrelated);
        assert_eq!(publisher.reply(&json!({"request_id":7,"ok":true}), next), PoseReply::Unrelated);
        assert_eq!(publisher.reply(&json!({"request_id":"pose:2:1","ok":false,"error":"permission_denied"}), next),
            PoseReply::Rejected("permission_denied".into()));
    }
}
