//! Core `embedded-v1` control plane shared by Conductor and packaged runtimes.
//!
//! These are blocking worker APIs, never render-thread calls. Each request uses
//! the project network policy, pins validated DNS addresses, refuses redirects,
//! and resolves origin-scoped credentials at dispatch. Credentials are absent
//! from every public descriptor and membership. Joining is separate from
//! creation; leaving revokes only this membership and never publishes a stage.

use crate::{error::CollabError, session::SessionMode};
use idtx_net_guard::NetworkPolicy;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Read, time::Duration};

pub const EMBEDDED_PROFILE: &str = "embedded-v1";
pub const PRESENCE_FEATURE: &str = "runtime_presence_v1";
pub const COMMON_FEATURES: [&str; 4] = [
    "canonical_results_v1",
    "snapshot_v1",
    "typed_attributes_v1",
    "atomic_creation_v1",
];
const MAX_CONTROL_BODY: usize = 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Permissions {
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub edit: bool,
    #[serde(default)]
    pub manage: bool,
    #[serde(default)]
    pub presence_read: bool,
    #[serde(default)]
    pub presence_publish: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageDescriptor {
    pub stage_id: String,
    pub usd_file: String,
    pub name: String,
    pub collaboration_root: String,
    pub eligible: bool,
    #[serde(default)]
    pub eligibility_reasons: Vec<String>,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub revision: String,
    pub meters_per_unit: Option<f64>,
    pub up_axis: Option<String>,
    #[serde(default)]
    pub replayed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagePage {
    pub stages: Vec<StageDescriptor>,
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
    pub next_offset: Option<usize>,
}

/// Reuse the same idempotency key after an uncertain stage-creation outcome.
/// ACL keys are authenticated principal IDs, not display names or wildcards.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateStageRequest {
    pub name: String,
    pub idempotency_key: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub acl: BTreeMap<String, Permissions>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PersistencePolicy {
    Ephemeral,
    #[default]
    PersistentWorkspace,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDescriptor {
    pub session_id: String,
    pub usd_file: String,
    pub mode: SessionMode,
    pub profile: String,
    #[serde(default)]
    pub stage_id: String,
    #[serde(default)]
    pub collaboration_root: String,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub client_count: u64,
    #[serde(default)]
    pub capacity: u64,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub epoch: String,
    #[serde(default)]
    pub base_revision: String,
    #[serde(default)]
    pub content_revision: String,
    #[serde(default)]
    pub server_seq: u64,
    #[serde(default)]
    pub durable_seq: u64,
    #[serde(default)]
    pub persistence_policy: PersistencePolicy,
    #[serde(default)]
    pub auto_commit: bool,
    #[serde(default)]
    pub protocol: String,
}

impl SessionDescriptor {
    /// A mode token alone does not imply an enforced embedded content policy.
    pub fn validate(
        &self,
        expected_mode: SessionMode,
        participant: bool,
    ) -> Result<(), CollabError> {
        if !expected_mode.is_collaborative() || self.mode != expected_mode {
            return Err(contract(
                "stored session mode does not match the requested collaborative mode",
            ));
        }
        if self.profile != EMBEDDED_PROFILE || self.collaboration_root != "/World" {
            return Err(contract(
                "session lacks the supported embedded-v1 protected /World root",
            ));
        }
        if !self.permissions.read {
            return Err(contract("session read permission is required"));
        }
        if !self.protocol.is_empty() && self.protocol != "protobuf-binary" {
            return Err(contract("unsupported collaboration wire protocol"));
        }
        for feature in required_features(participant) {
            if !self.features.iter().any(|candidate| candidate == feature) {
                return Err(contract(format!(
                    "required session feature is unavailable: {feature}"
                )));
            }
        }
        if participant
            && (self.mode != SessionMode::CollaborativeRuntime
                || !self.permissions.presence_publish)
        {
            return Err(contract(
                "runtime participation requires runtime mode and presence publish permission",
            ));
        }
        Ok(())
    }
}

/// Session creation is deliberately not retried automatically: Core does not
/// provide a session-creation idempotency key. Browse after an uncertain result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateEmbeddedSessionRequest {
    pub stage_id: String,
    pub mode: SessionMode,
    pub persistence_policy: PersistencePolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Membership {
    pub session_id: String,
    pub membership_id: String,
    pub client_id: String,
    pub principal: String,
    pub expires_at: i64,
    pub mode: SessionMode,
    pub profile: String,
    pub role: String,
    pub features: Vec<String>,
    pub permissions: Permissions,
    /// Relative, credential-free socket location returned only after admission.
    pub ws_url: String,
    pub session: SessionDescriptor,
}

#[derive(Debug, Clone)]
pub struct MultiplayerClient {
    base: Url,
    policy: NetworkPolicy,
}

impl MultiplayerClient {
    /// Only a server origin is accepted. A stage URL cannot choose another
    /// credential authority by smuggling a path, userinfo, or query.
    pub fn new(base_url: &str, policy: NetworkPolicy) -> Result<Self, CollabError> {
        let base = Url::parse(base_url).map_err(|_| contract("invalid Core origin"))?;
        let origin =
            idtx_auth::Origin::from_url(base_url).map_err(|_| contract("invalid Core origin"))?;
        if base.path() != "/" || base.query().is_some() || base.fragment().is_some() {
            return Err(contract("Core URL must be an HTTP(S) origin"));
        }
        let base = Url::parse(&origin.to_string()).map_err(|_| contract("invalid Core origin"))?;
        Ok(Self { base, policy })
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    /// Authenticate against Core, then publish the bearer into the shared
    /// exact-origin store used by HTTP asset resolution and collaboration.
    /// The password and token never enter a behavior result or a stage.
    pub fn login(&self, username: &str, password: &str) -> Result<(), CollabError> {
        #[derive(Deserialize)]
        struct Login {
            access_token: String,
            token_type: Option<String>,
        }
        if username.is_empty() || username.len() > 1024 || password.len() > 16 * 1024 {
            return Err(contract("invalid login input"));
        }
        let before = idtx_auth::revision();
        let reply: Login = self.request(
            Method::POST,
            self.endpoint(&["auth", "login"])?,
            Some(&json!({"username": username, "password": password})),
            false,
        )?;
        if reply
            .token_type
            .as_deref()
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("bearer"))
        {
            return Err(contract("Core returned an unsupported token type"));
        }
        // A logout or replacement login while this request was pending wins.
        if idtx_auth::revision() != before {
            return Err(contract("login was superseded"));
        }
        idtx_auth::set_bearer_token_for_origins(&[self.base_url().into()], reply.access_token)
            .map_err(|error| contract(error.to_string()))
    }

    pub fn protocol(&self) -> Result<Value, CollabError> {
        self.request(Method::GET, self.endpoint(&["protocol"])?, None, true)
    }

    pub fn list_stages(
        &self,
        offset: usize,
        limit: usize,
        name_contains: &str,
    ) -> Result<StagePage, CollabError> {
        if !(1..=200).contains(&limit) || name_contains.len() > 256 {
            return Err(contract("invalid catalog page"));
        }
        let mut url = self.endpoint(&["stages"])?;
        url.query_pairs_mut()
            .append_pair("eligible", "true")
            .append_pair("offset", &offset.to_string())
            .append_pair("limit", &limit.to_string())
            .append_pair("name_contains", name_contains);
        self.request(Method::GET, url, None, true)
    }

    pub fn create_stage(
        &self,
        request: &CreateStageRequest,
    ) -> Result<StageDescriptor, CollabError> {
        if request.name.is_empty()
            || request.name.len() > 128
            || request.name.chars().any(char::is_control)
            || request.idempotency_key.is_empty()
            || request.idempotency_key.len() > 128
            || request.acl.len() > 256
        {
            return Err(contract("invalid stage name, idempotency key, or ACL"));
        }
        let mut body = serde_json::to_value(request)?;
        body["template"] = json!("empty");
        body["collaboration_root"] = json!("/World");
        body["meters_per_unit"] = json!(1.0);
        body["up_axis"] = json!("Y");
        self.request(Method::POST, self.endpoint(&["stages"])?, Some(&body), true)
    }

    pub fn list_sessions(&self, mode: SessionMode) -> Result<Vec<SessionDescriptor>, CollabError> {
        #[derive(Deserialize)]
        struct Envelope {
            sessions: Vec<SessionDescriptor>,
        }
        if !mode.is_collaborative() {
            return Err(contract("embedded sessions require a collaborative mode"));
        }
        let mut url = self.endpoint(&["sessions"])?;
        url.query_pairs_mut().append_pair("mode", mode.as_str());
        let reply: Envelope = self.request(Method::GET, url, None, true)?;
        Ok(reply
            .sessions
            .into_iter()
            .filter(|session| {
                session
                    .validate(mode, mode == SessionMode::CollaborativeRuntime)
                    .is_ok()
            })
            .collect())
    }

    pub fn create_session(
        &self,
        request: &CreateEmbeddedSessionRequest,
    ) -> Result<SessionDescriptor, CollabError> {
        if !request.mode.is_collaborative() {
            return Err(contract("embedded sessions require a collaborative mode"));
        }
        let participant = request.mode == SessionMode::CollaborativeRuntime;
        let mut body = serde_json::to_value(request)?;
        body["profile"] = json!(EMBEDDED_PROFILE);
        body["auto_commit"] = json!(false);
        body["required_features"] = json!(required_features(participant));
        let session: SessionDescriptor = self.request(
            Method::POST,
            self.endpoint(&["sessions"])?,
            Some(&body),
            true,
        )?;
        session.validate(request.mode, participant)?;
        Ok(session)
    }

    pub fn session(
        &self,
        session_id: &str,
        mode: SessionMode,
    ) -> Result<SessionDescriptor, CollabError> {
        identifier(session_id)?;
        let mut url = self.endpoint(&["sessions", session_id])?;
        url.query_pairs_mut().append_pair("mode", mode.as_str());
        let session: SessionDescriptor = self.request(Method::GET, url, None, true)?;
        session.validate(mode, false)?;
        Ok(session)
    }

    pub fn join(
        &self,
        session_id: &str,
        mode: SessionMode,
        participant: bool,
    ) -> Result<Membership, CollabError> {
        identifier(session_id)?;
        if !mode.is_collaborative() || (participant && mode != SessionMode::CollaborativeRuntime) {
            return Err(contract(
                "participant admission requires collaborative_runtime",
            ));
        }
        let membership: Membership = self.request(
            Method::POST,
            self.endpoint(&["sessions", session_id, "join"])?,
            Some(&json!({"profile": EMBEDDED_PROFILE, "mode": mode,
                "role": if participant { "participant" } else { "observer" },
                "required_features": required_features(participant)})),
            true,
        )?;
        membership.session.validate(mode, participant)?;
        if membership.session_id != session_id
            || membership.session.session_id != session_id
            || membership.mode != mode
            || membership.profile != EMBEDDED_PROFILE
            || required_features(participant)
                .iter()
                .any(|feature| !membership.features.iter().any(|found| found == feature))
            || (participant
                && (membership.role != "participant" || !membership.permissions.presence_publish))
        {
            return Err(contract(
                "Core admission did not match the requested session or features",
            ));
        }
        identifier(&membership.membership_id)?;
        self.websocket_url(&membership)?;
        Ok(membership)
    }

    /// Use the authorized membership URL exactly, without attaching secrets.
    /// Credentials are resolved by the socket worker immediately before open.
    pub fn websocket_url(&self, membership: &Membership) -> Result<String, CollabError> {
        if !membership.ws_url.starts_with("/ws?") || membership.ws_url.starts_with("//") {
            return Err(contract("unexpected membership WebSocket route"));
        }
        let mut url = self
            .base
            .join(&membership.ws_url)
            .map_err(|_| contract("invalid membership WebSocket URL"))?;
        if idtx_auth::Origin::from_url(url.as_str()).ok()
            != idtx_auth::Origin::from_url(self.base.as_str()).ok()
        {
            return Err(contract("membership WebSocket URL changed Core origin"));
        }
        let pairs: BTreeMap<_, _> = url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        if pairs.get("sid") != Some(&membership.session_id)
            || pairs.get("membership_id") != Some(&membership.membership_id)
            || pairs.get("mode").map(String::as_str) != Some(membership.mode.as_str())
            || pairs.get("profile").map(String::as_str) != Some(EMBEDDED_PROFILE)
            || url.fragment().is_some()
        {
            return Err(contract("membership WebSocket identity mismatch"));
        }
        let scheme = if self.base.scheme() == "https" {
            "wss"
        } else {
            "ws"
        };
        url.set_scheme(scheme)
            .map_err(|()| contract("invalid WebSocket scheme"))?;
        Ok(url.into())
    }

    pub fn leave(&self, session_id: &str, membership_id: &str) -> Result<(), CollabError> {
        identifier(session_id)?;
        identifier(membership_id)?;
        let response = self.send(
            Method::DELETE,
            self.endpoint(&["sessions", session_id, "memberships", membership_id])?,
            None,
            true,
        )?;
        if response.status().is_success() || response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        Err(response_error(response)?)
    }

    pub fn checkpoint(&self, session_id: &str) -> Result<Value, CollabError> {
        identifier(session_id)?;
        self.request(
            Method::POST,
            self.endpoint(&["sessions", session_id, "checkpoint"])?,
            None,
            true,
        )
    }

    /// Explicit management operation. Ordinary leave never invokes this.
    pub fn end_session(&self, session_id: &str) -> Result<(), CollabError> {
        identifier(session_id)?;
        let response = self.send(
            Method::DELETE,
            self.endpoint(&["sessions", session_id])?,
            None,
            true,
        )?;
        if response.status().is_success() || response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        Err(response_error(response)?)
    }

    /// Publishing is explicit and conditional on the last source revision.
    pub fn publish(
        &self,
        session_id: &str,
        base_revision: &str,
        idempotency_key: &str,
    ) -> Result<Value, CollabError> {
        identifier(session_id)?;
        if base_revision.is_empty() || idempotency_key.is_empty() {
            return Err(contract("publish requires revision and idempotency key"));
        }
        self.request(
            Method::POST,
            self.endpoint(&["sessions", session_id, "commit"])?,
            Some(&json!({"base_revision": base_revision, "idempotency_key": idempotency_key})),
            true,
        )
    }

    pub fn operation(&self, session_id: &str, operation_id: &str) -> Result<Value, CollabError> {
        identifier(session_id)?;
        identifier(operation_id)?;
        self.request(
            Method::GET,
            self.endpoint(&["sessions", session_id, "operations", operation_id])?,
            None,
            true,
        )
    }

    pub fn mutation_receipt(
        &self,
        session_id: &str,
        membership_id: &str,
        request_id: u64,
    ) -> Result<Value, CollabError> {
        identifier(session_id)?;
        identifier(membership_id)?;
        self.request(
            Method::GET,
            self.endpoint(&[
                "sessions",
                session_id,
                "memberships",
                membership_id,
                "requests",
                &request_id.to_string(),
            ])?,
            None,
            true,
        )
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url, CollabError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| contract("invalid Core origin"))?
            .clear()
            .extend(["api", "v1"])
            .extend(segments);
        Ok(url)
    }

    fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        authenticated: bool,
    ) -> Result<T, CollabError> {
        let response = self.send(method, url, body, authenticated)?;
        if !response.status().is_success() {
            return Err(response_error(response)?);
        }
        Ok(serde_json::from_slice(&read_body(
            response,
            self.policy.max_response_bytes().min(MAX_CONTROL_BODY),
        )?)?)
    }

    fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        authenticated: bool,
    ) -> Result<reqwest::blocking::Response, CollabError> {
        let endpoint = idtx_net_guard::validate_endpoint(url.as_str(), &self.policy)
            .map_err(|error| CollabError::NetworkPolicy(error.to_string()))?;
        let client = idtx_net_guard::locked_client(&endpoint, Duration::from_secs(30))?;
        let mut request = client.request(method, url.clone());
        if authenticated {
            let header = idtx_auth::authorization_header_for(url.as_str())
                .ok_or(CollabError::Unauthorized)?;
            request = request.header(reqwest::header::AUTHORIZATION, header);
        }
        if let Some(body) = body {
            if serde_json::to_vec(body)?.len() > 64 * 1024 {
                return Err(contract("control request exceeds 64 KiB"));
            }
            request = request.json(body);
        }
        Ok(request.send()?)
    }
}

fn contract(message: impl Into<String>) -> CollabError {
    CollabError::Contract(message.into())
}
fn identifier(value: &str) -> Result<(), CollabError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(contract("invalid Core resource identifier"));
    }
    Ok(())
}
#[must_use]
pub fn required_features(participant: bool) -> Vec<&'static str> {
    COMMON_FEATURES
        .into_iter()
        .chain(participant.then_some(PRESENCE_FEATURE))
        .collect()
}
fn read_body(response: reqwest::blocking::Response, limit: usize) -> Result<Vec<u8>, CollabError> {
    let mut bytes = Vec::new();
    response.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(contract("Core response exceeds control-plane body limit"));
    }
    Ok(bytes)
}
fn response_error(response: reqwest::blocking::Response) -> Result<CollabError, CollabError> {
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Ok(CollabError::Unauthorized);
    }
    Ok(CollabError::Http {
        status: status.as_u16(),
        body: String::from_utf8_lossy(&read_body(response, MAX_CONTROL_BODY)?).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn descriptor(mode: SessionMode) -> SessionDescriptor {
        serde_json::from_value(json!({
            "session_id":"session-1", "usd_file":"worlds/stage-1.usda", "stage_id":"stage-1",
            "mode":mode, "profile":"embedded-v1", "collaboration_root":"/World",
            "features":required_features(mode == SessionMode::CollaborativeRuntime),
            "permissions":{"read":true,"edit":false,"presence_read":true,"presence_publish":true}
        }))
        .unwrap()
    }

    #[test]
    fn modes_and_presence_are_negotiated_independently() {
        let edit = descriptor(SessionMode::CollaborativeEdit);
        assert!(edit.validate(SessionMode::CollaborativeEdit, false).is_ok());
        assert!(
            edit.validate(SessionMode::CollaborativeRuntime, false)
                .is_err()
        );
        assert!(edit.validate(SessionMode::CollaborativeEdit, true).is_err());
        let mut runtime = descriptor(SessionMode::CollaborativeRuntime);
        assert!(
            runtime
                .validate(SessionMode::CollaborativeRuntime, true)
                .is_ok()
        );
        runtime
            .features
            .retain(|feature| feature != PRESENCE_FEATURE);
        assert!(
            runtime
                .validate(SessionMode::CollaborativeRuntime, false)
                .is_ok()
        );
        assert!(
            runtime
                .validate(SessionMode::CollaborativeRuntime, true)
                .is_err()
        );
        runtime.profile = "legacy".into();
        assert!(
            runtime
                .validate(SessionMode::CollaborativeRuntime, false)
                .is_err()
        );
        assert!(serde_json::from_str::<SessionMode>("\"other_mode\"").is_err());
    }

    #[test]
    fn catalog_nullable_metadata_and_legacy_null_socket_are_supported() {
        let page: StagePage = serde_json::from_value(json!({"stages":[{
            "stage_id":"file:scene.usda", "usd_file":"scene.usda", "name":"Scene",
            "collaboration_root":"/World", "eligible":false, "meters_per_unit":null, "up_axis":null,
            "eligibility_reasons":["unmanaged_asset_requires_stage_creation"]
        }], "offset":0, "limit":20, "total":1, "next_offset":null}))
        .unwrap();
        assert!(!page.stages[0].eligible);
        let legacy_list: crate::session::SessionListItem = serde_json::from_value(json!({
            "session_id":"a", "usd_file":"b", "mode":"collaborative_runtime",
            "client_count":0, "created_at":0, "ws_url":null
        }))
        .unwrap();
        assert!(legacy_list.ws_url.is_empty());
    }

    #[test]
    fn membership_socket_cannot_replace_origin_or_identity() {
        let client =
            MultiplayerClient::new("http://localhost:8080", NetworkPolicy::denied()).unwrap();
        let session = descriptor(SessionMode::CollaborativeRuntime);
        let mut membership = Membership { session_id:session.session_id.clone(), membership_id:"member-1".into(),
            client_id:"client-1".into(), principal:"alice".into(), expires_at:42, mode:session.mode,
            profile:EMBEDDED_PROFILE.into(), role:"participant".into(), features:session.features.clone(),
            permissions:session.permissions.clone(),
            ws_url:"/ws?sid=session-1&membership_id=member-1&mode=collaborative_runtime&profile=embedded-v1".into(), session };
        assert!(
            client
                .websocket_url(&membership)
                .unwrap()
                .starts_with("ws://localhost:8080/ws?")
        );
        for path in [
            "//evil.example/ws",
            "https://evil.example/ws",
            "/ws?sid=other",
            "/api/v1/auth/login",
        ] {
            membership.ws_url = path.into();
            assert!(client.websocket_url(&membership).is_err(), "{path}");
        }
        for origin in [
            "http://user:secret@localhost:8080",
            "http://localhost:8080/path",
            "http://localhost:8080/?q=1",
        ] {
            assert!(MultiplayerClient::new(origin, NetworkPolicy::denied()).is_err());
        }
    }

    fn server(reply: &str) -> (String, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let reply = reply.to_owned();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let size = stream.read(&mut chunk).unwrap();
                if size == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..size]);
                if let Some(end) = request.windows(4).position(|value| value == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&request[..end]);
                    let body = header
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + body {
                        break;
                    }
                }
            }
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply).unwrap();
            String::from_utf8(request).unwrap()
        });
        (base, worker)
    }

    #[test]
    fn authenticated_catalog_uses_policy_and_exact_core_query() {
        let (base, worker) =
            server(r#"{"stages":[],"offset":20,"limit":20,"total":20,"next_offset":null}"#);
        idtx_auth::set_bearer_token_for_origins(&[base.clone()], "synthetic-catalog-token")
            .unwrap();
        let policy = NetworkPolicy::new(true, vec!["127.0.0.1".into()])
            .with_private_hosts(vec!["127.0.0.1".into()]);
        let client = MultiplayerClient::new(&base, policy).unwrap();
        assert!(
            client
                .list_stages(20, 20, "my world")
                .unwrap()
                .stages
                .is_empty()
        );
        let request = worker.join().unwrap();
        assert!(request.starts_with(
            "GET /api/v1/stages?eligible=true&offset=20&limit=20&name_contains=my+world "
        ));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer synthetic-catalog-token")
        );
        idtx_auth::clear_origin(&base).unwrap();
        assert!(
            MultiplayerClient::new(&base, NetworkPolicy::denied())
                .unwrap()
                .list_stages(0, 20, "")
                .is_err()
        );
    }

    #[test]
    fn creation_preserves_stage_acl_and_idempotency_key() {
        let reply = json!({"stage_id":"stage-1","usd_file":"worlds/stage-1.usda","name":"World",
            "collaboration_root":"/World","eligible":true,"meters_per_unit":1.0,"up_axis":"Y"});
        let (base, worker) = server(&reply.to_string());
        idtx_auth::set_bearer_token_for_origins(&[base.clone()], "synthetic-create-token").unwrap();
        let policy = NetworkPolicy::new(true, vec!["127.0.0.1".into()])
            .with_private_hosts(vec!["127.0.0.1".into()]);
        let client = MultiplayerClient::new(&base, policy).unwrap();
        let permissions = Permissions {
            read: true,
            edit: true,
            presence_read: true,
            presence_publish: true,
            ..Default::default()
        };
        client
            .create_stage(&CreateStageRequest {
                name: "World".into(),
                idempotency_key: "retry-safe-key".into(),
                acl: BTreeMap::from([("second-principal".into(), permissions.clone())]),
            })
            .unwrap();
        let request = worker.join().unwrap();
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["idempotency_key"], "retry-safe-key");
        assert_eq!(
            body["acl"]["second-principal"],
            serde_json::to_value(permissions).unwrap()
        );
        assert_eq!(body["meters_per_unit"], 1.0);
        assert_eq!(body["template"], "empty");
        idtx_auth::clear_origin(&base).unwrap();
    }
}
