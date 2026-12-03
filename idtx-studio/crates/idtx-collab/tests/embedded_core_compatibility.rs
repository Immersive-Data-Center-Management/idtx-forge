//! Opt-in acceptance test against a real enhanced Core deployment.
//!
//! Set IDTX_TEST_SERVER_URL, IDTX_TEST_SERVER_USERNAME and
//! IDTX_TEST_SERVER_PASSWORD in the test process environment, then run:
//! `cargo test -p idtx-collab --test embedded_core_compatibility -- --ignored --nocapture`.
//! Creates one named disposable managed stage and ephemeral sessions. Sessions
//! are torn down even on test failure. Core has no stage-delete REST endpoint,
//! so the empty disposable stage remains identifiable by its printed ID.
//! Never run this with a working stage supplied by a developer.

use idtx_collab::{
    client::{
        CollabClient, MutationResult, MutationStatus, RemoteEdit, RemoteEditKind,
        RemoteWorldTransform,
    },
    multiplayer::{
        CreateEmbeddedSessionRequest, CreateStageRequest, Membership, MultiplayerClient,
        PersistencePolicy,
    },
    session::SessionMode,
};
use idtx_net_guard::NetworkPolicy;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Cleanup {
    api: MultiplayerClient,
    sessions: Vec<String>,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        for id in &self.sessions {
            if let Err(error) = self.api.end_session(id) {
                eprintln!("Could not remove disposable test session {id}: {error}");
            }
        }
    }
}

fn connect(
    api: &MultiplayerClient,
    membership: &Membership,
    policy: &NetworkPolicy,
) -> CollabClient {
    CollabClient::connect_shared_policy(
        &api.websocket_url(membership).unwrap(),
        &membership.session_id,
        policy.clone(),
    )
    .unwrap()
}

fn ready(client: &CollabClient) -> Value {
    ready_with_edits(client).0
}
fn ready_with_edits(client: &CollabClient) -> (Value, Vec<RemoteEdit>) {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut handshake = None;
    let mut edits = Vec::new();
    loop {
        for frame in client.drain_presence() {
            if frame["type"] == "collaboration.handshake" {
                handshake = Some(frame);
            }
        }
        // Disposable sources are empty; this suite checks transport readiness.
        // Composed USD readiness is covered by studio-session integration tests.
        while let Some(edit) = client.next_inbound() {
            assert!(client.acknowledge_inbound(&edit));
            edits.push(edit);
        }
        if client.is_synced() && handshake.is_some() {
            return (handshake.unwrap(), edits);
        }
        assert!(
            client.is_connected(),
            "Core disconnected before snapshot readiness: {:?}",
            client.drain_events()
        );
        assert!(Instant::now() < deadline, "Core snapshot timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_mutation(client: &CollabClient, request_id: u64) -> (MutationResult, Vec<RemoteEdit>) {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut edits = Vec::new();
    loop {
        while let Some(edit) = client.next_inbound() {
            assert!(client.acknowledge_inbound(&edit));
            edits.push(edit);
        }
        for result in client.drain_mutation_results() {
            if result.request_id == request_id {
                return (result, edits);
            }
        }
        assert!(
            client.is_connected(),
            "Core disconnected while awaiting a mutation: {:?}",
            client.drain_events()
        );
        assert!(Instant::now() < deadline, "Core mutation result timed out");
        thread::sleep(Duration::from_millis(5));
    }
}
fn wait_edit(client: &CollabClient, predicate: impl Fn(&RemoteEdit) -> bool) -> RemoteEdit {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        while let Some(edit) = client.next_inbound() {
            assert!(client.acknowledge_inbound(&edit));
            if predicate(&edit) {
                return edit;
            }
        }
        assert!(Instant::now() < deadline, "Core peer edit timed out");
        thread::sleep(Duration::from_millis(5));
    }
}
fn translation(edit: &RemoteEdit) -> Option<[f64; 3]> {
    match &edit.kind {
        RemoteEditKind::Separate { translation, .. } => Some(*translation),
        RemoteEditKind::Matrix(matrix) => Some([matrix[12], matrix[13], matrix[14]]),
        RemoteEditKind::CreatePrim {
            world: Some(RemoteWorldTransform::Separate { translation, .. }),
            ..
        } => Some(*translation),
        RemoteEditKind::CreatePrim {
            world: Some(RemoteWorldTransform::Matrix(matrix)),
            ..
        } => Some([matrix[12], matrix[13], matrix[14]]),
        _ => None,
    }
}
fn matrix(edit: &RemoteEdit) -> Option<[f64; 16]> {
    let transform = match &edit.kind {
        RemoteEditKind::Matrix(matrix) => RemoteWorldTransform::Matrix(*matrix),
        RemoteEditKind::Separate {
            translation,
            rotation_deg,
            scale,
        } => RemoteWorldTransform::Separate {
            translation: *translation,
            rotation_deg: *rotation_deg,
            scale: *scale,
        },
        RemoteEditKind::CreatePrim {
            world: Some(world), ..
        } => world.clone(),
        _ => return None,
    };
    Some(match transform {
        RemoteWorldTransform::Matrix(matrix) => matrix,
        RemoteWorldTransform::Separate {
            translation,
            rotation_deg,
            scale,
        } => {
            let [rx, ry, rz] = rotation_deg.map(f64::to_radians);
            glam::DMat4::from_scale_rotation_translation(
                glam::DVec3::from_array(scale),
                glam::DQuat::from_euler(glam::EulerRot::ZYX, rz, ry, rx),
                glam::DVec3::from_array(translation),
            )
            .to_cols_array()
        }
    })
}

fn wait_presence(client: &CollabClient, predicate: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        for frame in client.drain_presence() {
            if predicate(&frame) {
                return frame;
            }
        }
        assert!(
            client.is_connected(),
            "Core disconnected: {:?}",
            client.drain_events()
        );
        assert!(
            Instant::now() < deadline,
            "expected Core presence event timed out"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "requires explicit IDTX_TEST_SERVER_* credentials; creates a disposable managed stage"]
fn runtime_memberships_relay_presence_without_scene_edits_and_edit_mode_denies_presence() {
    assert_eq!(
        std::env::var("IDTX_TEST_ALLOW_STAGE_RETENTION").as_deref(),
        Ok("yes"),
        "set IDTX_TEST_ALLOW_STAGE_RETENTION=yes only after accepting the retained disposable stage"
    );
    let base = std::env::var("IDTX_TEST_SERVER_URL").expect("set IDTX_TEST_SERVER_URL");
    let user = std::env::var("IDTX_TEST_SERVER_USERNAME").expect("set IDTX_TEST_SERVER_USERNAME");
    let password =
        std::env::var("IDTX_TEST_SERVER_PASSWORD").expect("set IDTX_TEST_SERVER_PASSWORD");
    let parsed = reqwest::Url::parse(&base).unwrap();
    let host = parsed.host_str().unwrap().to_owned();
    let policy = NetworkPolicy::new(true, vec![host.clone()]).with_private_hosts(vec![host]);
    let api = MultiplayerClient::new(&base, policy.clone()).unwrap();
    api.login(&user, &password)
        .expect("Core login must succeed");
    let protocol = api.protocol().unwrap();
    assert_eq!(protocol["presence"]["feature"], "runtime_presence_v1");
    assert_eq!(protocol["presence"]["wire"], "json-text");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // Set a fixed key for retries: Core returns the same exact managed stage.
    let stage_key = std::env::var("IDTX_TEST_STAGE_KEY")
        .unwrap_or_else(|_| format!("studio-test-{}-{nonce}", std::process::id()));
    let request = CreateStageRequest {
        name: format!("Studio disposable multiplayer test {stage_key}"),
        idempotency_key: stage_key,
        acl: BTreeMap::new(),
    };
    let stage = api.create_stage(&request).unwrap();
    eprintln!(
        "Disposable Core stage retained (no stage-delete API): {} ({})",
        stage.stage_id, stage.usd_file
    );
    assert!(stage.eligible);
    assert_eq!(stage.meters_per_unit, Some(1.0));
    assert_eq!(stage.up_axis.as_deref(), Some("Y"));
    assert_eq!(
        api.create_stage(&request).unwrap().stage_id,
        stage.stage_id,
        "stage retry must be idempotent"
    );
    let mut offset = 0;
    loop {
        let page = api.list_stages(offset, 200, &request.name).unwrap();
        if page
            .stages
            .iter()
            .any(|entry| entry.stage_id == stage.stage_id)
        {
            break;
        }
        offset = page
            .next_offset
            .expect("created stage must appear in eligible catalog");
    }
    let mut cleanup = Cleanup {
        api: api.clone(),
        sessions: Vec::new(),
    };
    let session = api
        .create_session(&CreateEmbeddedSessionRequest {
            stage_id: stage.stage_id.clone(),
            mode: SessionMode::CollaborativeRuntime,
            persistence_policy: PersistencePolicy::Ephemeral,
        })
        .unwrap();
    cleanup.sessions.push(session.session_id.clone());
    assert!(
        api.list_sessions(SessionMode::CollaborativeRuntime)
            .unwrap()
            .iter()
            .any(|item| item.session_id == session.session_id)
    );
    let member_a = api
        .join(&session.session_id, SessionMode::CollaborativeRuntime, true)
        .unwrap();
    let member_b = api
        .join(&session.session_id, SessionMode::CollaborativeRuntime, true)
        .unwrap();
    assert_ne!(
        member_a.membership_id, member_b.membership_id,
        "same-account clients are separate participants"
    );
    let client_a = connect(&api, &member_a, &policy);
    let client_b = connect(&api, &member_b, &policy);
    let handshake_a = ready(&client_a);
    let handshake_b = ready(&client_b);
    let incarnation_a = handshake_a["presence"]["incarnation"]
        .as_u64()
        .expect("numeric connection incarnation");
    let incarnation_b = handshake_b["presence"]["incarnation"].as_u64().unwrap();
    let before = api
        .session(&session.session_id, SessionMode::CollaborativeRuntime)
        .unwrap();
    assert!(client_a.send_presence(json!({"type":"presence.activate","incarnation":incarnation_a,"generation":1,"request_id":"activate-a"})));
    assert!(client_b.send_presence(json!({"type":"presence.activate","incarnation":incarnation_b,"generation":1,"request_id":"activate-b"})));
    assert_eq!(
        wait_presence(&client_a, |frame| frame["request_id"] == "activate-a")["ok"],
        true
    );
    assert_eq!(
        wait_presence(&client_b, |frame| frame["request_id"] == "activate-b")["ok"],
        true
    );
    let nodes = json!({"head":{"position":[1.25,1.7,-2.5],"rotation":[0.0,0.0,0.0,1.0]}});
    assert!(client_a.send_presence(
        json!({"type":"presence.pose","incarnation":incarnation_a,"generation":1,
        "sequence":1,"frame":"collaboration_root","nodes":nodes,"request_id":"pose-a"})
    ));
    let received = wait_presence(&client_b, |frame| {
        frame["type"] == "presence.pose" && frame["participant_id"] == member_a.membership_id
    });
    assert_eq!(received["nodes"], nodes);
    assert_eq!(received["incarnation"], incarnation_a);
    assert_eq!(
        wait_presence(&client_a, |frame| frame["request_id"] == "pose-a")["ok"],
        true
    );
    assert!(client_a.operation_journal().is_empty());
    assert!(client_b.operation_journal().is_empty());
    let after_presence = api
        .session(&session.session_id, SessionMode::CollaborativeRuntime)
        .unwrap();
    assert_eq!(
        before.server_seq, after_presence.server_seq,
        "presence must not advance scene revisions"
    );
    assert_eq!(before.durable_seq, after_presence.durable_seq);

    let initial = RemoteWorldTransform::Separate {
        translation: [2.0, 0.5, 1.0],
        rotation_deg: [0.0; 3],
        scale: [1.0; 3],
    };
    let create_ticket = client_a
        .send_create_prim_tracked("/World", "Cube", Some(initial))
        .unwrap();
    let (created, _) = wait_mutation(&client_a, create_ticket);
    assert_eq!(created.status, MutationStatus::Applied);
    let canonical = created
        .prim_path
        .expect("Core returns its canonical creation path");
    let peer_creation = wait_edit(&client_b, |edit| {
        edit.prim_path == canonical && matches!(edit.kind, RemoteEditKind::CreatePrim { .. })
    });
    assert_eq!(translation(&peer_creation), Some([2.0, 0.5, 1.0]));
    let moved = RemoteWorldTransform::Separate {
        translation: [3.0, 1.0, -2.0],
        rotation_deg: [15.0, 25.0, 35.0],
        scale: [1.5, 2.0, 0.75],
    };
    let move_ticket = client_a.send_transform_tracked(&canonical, moved).unwrap();
    let (movement, _) = wait_mutation(&client_a, move_ticket);
    assert_eq!(movement.status, MutationStatus::Applied);
    let peer_movement = wait_edit(&client_b, |edit| {
        edit.prim_path == canonical && translation(edit) == Some([3.0, 1.0, -2.0])
    });
    assert_eq!(translation(&peer_movement), Some([3.0, 1.0, -2.0]));
    let expected = glam::DMat4::from_scale_rotation_translation(
        glam::DVec3::new(1.5, 2.0, 0.75),
        glam::DQuat::from_euler(
            glam::EulerRot::ZYX,
            35.0f64.to_radians(),
            25.0f64.to_radians(),
            15.0f64.to_radians(),
        ),
        glam::DVec3::new(3.0, 1.0, -2.0),
    )
    .to_cols_array();
    assert!(
        matrix(&peer_movement)
            .unwrap()
            .iter()
            .zip(&expected)
            .all(|(a, b)| (a - b).abs() < 1e-5),
        "peer rotation and nonuniform scale must match the accepted local matrix"
    );
    let member_late = api
        .join(&session.session_id, SessionMode::CollaborativeRuntime, true)
        .unwrap();
    let client_late = connect(&api, &member_late, &policy);
    let (_, late_snapshot) = ready_with_edits(&client_late);
    assert!(
        late_snapshot.iter().any(|edit| edit.prim_path == canonical
            && matches!(edit.kind, RemoteEditKind::CreatePrim { .. })),
        "late join must receive shared creation"
    );
    assert!(
        late_snapshot
            .iter()
            .any(|edit| edit.prim_path == canonical && translation(edit) == Some([3.0, 1.0, -2.0])),
        "late join must receive the authoritative transform: {late_snapshot:?}"
    );
    assert!(
        late_snapshot
            .iter()
            .filter(|edit| edit.prim_path == canonical)
            .filter_map(matrix)
            .any(|matrix| matrix
                .iter()
                .zip(&expected)
                .all(|(a, b)| (a - b).abs() < 1e-5)),
        "late snapshot rotation and nonuniform scale must match peers"
    );
    assert!(
        client_late.send_presence(json!({"type":"presence.roster","request_id":"late-roster"}))
    );
    let roster = wait_presence(&client_late, |frame| frame["request_id"] == "late-roster");
    assert!(
        roster["result"]["participants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|peer| peer["participant_id"] == member_a.membership_id
                && peer["nodes"] == nodes
                && peer["presence_ready"] == true)
    );
    let after = api
        .session(&session.session_id, SessionMode::CollaborativeRuntime)
        .unwrap();
    assert!(
        after.server_seq > after_presence.server_seq,
        "shared edits must advance scene revisions"
    );
    api.leave(&session.session_id, &member_a.membership_id)
        .unwrap();
    wait_presence(&client_b, |frame| {
        frame["type"] == "presence.roster"
            && frame["participants"].as_array().is_some_and(|peers| {
                peers
                    .iter()
                    .all(|peer| peer["participant_id"] != member_a.membership_id)
            })
    });
    assert!(
        api.session(&session.session_id, SessionMode::CollaborativeRuntime)
            .is_ok(),
        "leaving must preserve the session"
    );
    client_a.close();
    client_b.close();
    client_late.close();
    api.leave(&session.session_id, &member_b.membership_id)
        .unwrap();
    api.leave(&session.session_id, &member_late.membership_id)
        .unwrap();

    let edit_session = api
        .create_session(&CreateEmbeddedSessionRequest {
            stage_id: stage.stage_id,
            mode: SessionMode::CollaborativeEdit,
            persistence_policy: PersistencePolicy::Ephemeral,
        })
        .unwrap();
    cleanup.sessions.push(edit_session.session_id.clone());
    assert!(
        api.join(
            &edit_session.session_id,
            SessionMode::CollaborativeRuntime,
            true
        )
        .is_err()
    );
    let observer = api
        .join(
            &edit_session.session_id,
            SessionMode::CollaborativeEdit,
            false,
        )
        .unwrap();
    let edit_client = connect(&api, &observer, &policy);
    let handshake = ready(&edit_client);
    assert!(handshake.get("presence").is_none());
    let edit_creation = edit_client
        .send_create_prim_tracked("/World", "Sphere", None)
        .unwrap();
    assert_eq!(
        wait_mutation(&edit_client, edit_creation).0.status,
        MutationStatus::Applied,
        "edit collaboration must support the same mutation facade without presence"
    );
    assert!(edit_client.send_presence(json!({"type":"presence.roster","request_id":"forbidden"})));
    let denied = wait_presence(&edit_client, |frame| frame["type"] == "presence.result");
    assert_eq!(denied["ok"], false);
    assert_eq!(denied["error"], "mode_mismatch");
    edit_client.close();
    api.leave(&edit_session.session_id, &observer.membership_id)
        .unwrap();
    for id in &cleanup.sessions {
        api.end_session(id).unwrap();
        assert!(
            matches!(
                api.session(id, SessionMode::CollaborativeRuntime),
                Err(idtx_collab::error::CollabError::Http { status: 404, .. })
            ),
            "test session must be removed"
        );
    }
    cleanup.sessions.clear();
    idtx_auth::clear_origin(&base).unwrap();
}

#[test]
#[ignore = "requires explicit IDTX_TEST_SERVER_* credentials; read-only authenticated API contract"]
fn authenticated_core_catalog_contract() {
    let base = std::env::var("IDTX_TEST_SERVER_URL").expect("set IDTX_TEST_SERVER_URL");
    let user = std::env::var("IDTX_TEST_SERVER_USERNAME").expect("set IDTX_TEST_SERVER_USERNAME");
    let password =
        std::env::var("IDTX_TEST_SERVER_PASSWORD").expect("set IDTX_TEST_SERVER_PASSWORD");
    let parsed = reqwest::Url::parse(&base).unwrap();
    let host = parsed.host_str().unwrap().to_owned();
    let policy = NetworkPolicy::new(true, vec![host.clone()]).with_private_hosts(vec![host]);
    let api = MultiplayerClient::new(&base, policy).unwrap();
    api.login(&user, &password)
        .expect("Core login must succeed");
    let protocol = api.protocol().unwrap();
    assert_eq!(protocol["presence"]["feature"], "runtime_presence_v1");
    assert_eq!(protocol["presence"]["wire"], "json-text");
    assert!(
        protocol["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|profile| profile == "embedded-v1")
    );
    let stages = api.list_stages(0, 20, "").unwrap();
    assert!(
        stages
            .stages
            .iter()
            .all(|stage| stage.eligible && stage.collaboration_root == "/World")
    );
    for mode in [
        SessionMode::CollaborativeRuntime,
        SessionMode::CollaborativeEdit,
    ] {
        assert!(
            api.list_sessions(mode)
                .unwrap()
                .iter()
                .all(|session| session.mode == mode)
        );
    }
    idtx_auth::clear_origin(&base).unwrap();
}
