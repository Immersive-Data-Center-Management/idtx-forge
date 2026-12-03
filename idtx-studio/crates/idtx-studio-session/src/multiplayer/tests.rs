//! Opt-in real Core + native USD + headless renderer flow.
//!
//! Set IDTX_TEST_SERVER_URL, IDTX_TEST_SERVER_USERNAME,
//! IDTX_TEST_SERVER_PASSWORD and IDTX_TEST_STAGE_ID to an existing disposable
//! embedded-compatible stage, then run this exact ignored test. The test creates
//! only an ephemeral session, ends that exact session even on failure, and never
//! creates, publishes, commits or deletes a stage. Credentials are never logged.
use super::*;
use idtx_behavior::{BehaviorManifest, Capabilities, entity_to_wire};
use idtx_behavior_abi::{BehaviorKind, Entity as WireEntity};
use idtx_collab::multiplayer::CreateEmbeddedSessionRequest;
use std::sync::atomic::AtomicU64;

struct SessionCleanup(Option<(MultiplayerClient, String)>);
impl Drop for SessionCleanup {
    fn drop(&mut self) {
        if let Some((core, id)) = self.0.take() {
            let _ = core.end_session(&id);
        }
    }
}

struct Pending {
    ticket: u64,
    entity: WireEntity,
    uuid: String,
}
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Admit through a real capability-gated WASM import. The native test only
/// dispatches the drained request; ticket ownership and bounded result slots
/// are identical to an authored behavior in Conductor. A second interaction
/// polls the terminal result and traps unless the host reports success.
fn request_guest(op: &MultiplayerOp) -> Vec<u8> {
    let name = if op.is_scene_edit() {
        "idtx_scene_edit_request"
    } else {
        "idtx_multiplayer_request"
    };
    let json = serde_json::to_vec(&op).unwrap();
    let data: String = json.iter().map(|byte| format!("\\{byte:02x}")).collect();
    wat::parse_str(format!(r#"(module
      (import "idtx" "{name}" (func $request (param i32 i32 i32) (result i32)))
      (import "idtx" "idtx_multiplayer_poll" (func $poll (param i64 i32 i32 i32) (result i32)))
      (import "idtx" "idtx_log" (func $log (param i32 i32 i32)))
      (memory (export "memory") 1)
      (global $started (mut i32) (i32.const 0))
      (data (i32.const 16) "{data}")
      (func (export "_idtx_abi_version") (result i32) i32.const 3)
      (func $expect (param $a i32) (param $b i32)
        (if (i32.ne (local.get $a) (local.get $b)) (then unreachable)))
      (func (export "_idtx_on_interact")
        (if (i32.eqz (global.get $started))
          (then
            (global.set $started (i32.const 1))
            (call $expect (call $request (i32.const 16) (i32.const {length}) (i32.const 8192)) (i32.const 0)))
          (else
            (call $expect (call $poll (i64.load (i32.const 8192)) (i32.const 16384) (i32.const 49152) (i32.const 8208)) (i32.const 0))
            (if (i32.ne (i32.load (i32.const 8212)) (i32.const 0))
              (then (call $log (i32.const 0) (i32.const 16384) (i32.load (i32.const 8216)))))
            (call $expect (i32.load (i32.const 8208)) (i32.const 1))
            (call $expect (i32.load (i32.const 8212)) (i32.const 0))))))"#, length=json.len())).unwrap()
}

#[test]
fn real_core_fixture_guest_links_without_network_access() {
    let wasm = request_guest(&MultiplayerOp::Leave);
    assert!(
        idtx_behavior::verify_link(&wasm, Capabilities::from_tokens(["multiplayer"]))
            .unwrap()
            .links
    );
}

fn submit(session: &mut StudioSession, op: MultiplayerOp) -> Pending {
    let wasm = request_guest(&op);
    let uuid = format!("multiplayer-test-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    session
        .behaviors
        .register_module(
            &wasm,
            BehaviorManifest {
                name: uuid.clone(),
                version: "1".into(),
                uuid: uuid.clone(),
                kind: BehaviorKind::Runtime,
                ship: true,
                params: Default::default(),
                inputs: vec![],
                capabilities: Capabilities::from_tokens(["multiplayer", "stage_edit"]),
                memory_mb: None,
            },
        )
        .unwrap();
    let entity = entity_to_wire(session.hydrator.world_mut().spawn_empty().id());
    session
        .behaviors
        .attach(session.hydrator.world_mut(), entity, &uuid)
        .unwrap();
    session
        .behaviors
        .interact(session.hydrator.world_mut(), entity);
    assert_eq!(
        session.behaviors.diagnostics(entity, &uuid).unwrap().2,
        0,
        "request admission trapped"
    );
    let mut requests = session.behaviors.drain_multiplayer_requests();
    assert_eq!(requests.len(), 1);
    let request = requests.remove(0);
    let ticket = request.ticket;
    assert!(session.behaviors.has_pending_multiplayer(ticket));
    let mut service = std::mem::take(&mut session.multiplayer);
    let result = service.dispatch(session, request);
    session.multiplayer = service;
    if let Err(reason) = result {
        finish(session, ticket, Err(reason));
    }
    Pending {
        ticket,
        entity,
        uuid,
    }
}

fn success(session: &mut StudioSession, pending: &Pending) {
    assert!(!session.behaviors.has_pending_multiplayer(pending.ticket));
    session
        .behaviors
        .interact(session.hydrator.world_mut(), pending.entity);
    assert_eq!(
        session
            .behaviors
            .diagnostics(pending.entity, &pending.uuid)
            .unwrap()
            .2,
        0,
        "terminal request failed; inspect the host diagnostic"
    );
}

fn pump_until(
    a: &mut StudioSession,
    b: &mut StudioSession,
    mut done: impl FnMut(&StudioSession, &StudioSession) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        // Drive the production frame path, including its successful-projection
        // completion barrier before a guest can consume a ready result.
        a.tick_behaviors(0.005);
        b.tick_behaviors(0.005);
        if done(a, b) {
            return;
        }
        assert!(Instant::now() < deadline, "multiplayer service timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn workspace(
    path: &std::path::Path,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    policy: &idtx_net_guard::NetworkPolicy,
    origin: &str,
) -> StudioSession {
    let mut session = StudioSession::open_with_gpu(
        path,
        device.clone(),
        queue.clone(),
        [32, 32],
        crate::TextureDecodeConfig::FULL_RESOLUTION,
        crate::RenderWorldUnitScale::METRE,
    )
    .unwrap();
    session.set_exec_network_policy(policy.clone());
    session.set_auth_origins(&[origin.to_owned()]).unwrap();
    session.set_play_state(PlayState::Playing);
    session
}

#[test]
#[ignore = "requires explicit Core credentials, existing disposable IDTX_TEST_STAGE_ID, OpenUSD and headless GPU"]
fn real_core_two_workspaces_join_edit_converge_and_leave() {
    let server = std::env::var("IDTX_TEST_SERVER_URL").expect("set IDTX_TEST_SERVER_URL");
    let user = std::env::var("IDTX_TEST_SERVER_USERNAME").expect("set IDTX_TEST_SERVER_USERNAME");
    let password =
        std::env::var("IDTX_TEST_SERVER_PASSWORD").expect("set IDTX_TEST_SERVER_PASSWORD");
    let stage_id =
        std::env::var("IDTX_TEST_STAGE_ID").expect("set an EXISTING disposable IDTX_TEST_STAGE_ID");
    let host = url::Url::parse(&server)
        .unwrap()
        .host_str()
        .unwrap()
        .to_owned();
    let policy =
        idtx_net_guard::NetworkPolicy::new(true, vec![host.clone()]).with_private_hosts(vec![host]);
    let core = MultiplayerClient::new(&server, policy.clone()).unwrap();
    core.login(&user, &password).expect("Core authentication");
    drop(password);
    let descriptor = core
        .create_session(&CreateEmbeddedSessionRequest {
            stage_id,
            mode: SessionMode::CollaborativeRuntime,
            persistence_policy: PersistencePolicy::Ephemeral,
        })
        .expect("create ephemeral session over existing stage");
    let mut cleanup = SessionCleanup(Some((core.clone(), descriptor.session_id.clone())));
    assert!(!descriptor.auto_commit);
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("workspace.usda");
    std::fs::write(
        &file,
        r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1
)
def Xform "World" {
    def Xform "Shared" {}
    def Xform "Local" {}
}
"#,
    )
    .unwrap();
    let cache = temp.path().join("cache");
    idtx_usd_resolver_http::install(&cache).unwrap();
    idtx_usd_resolver_http::set_network_policy(policy.clone());
    let (device, queue) = pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .unwrap()
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .unwrap()
    });
    let mut a = workspace(&file, &device, &queue, &policy, &server);
    let mut b = workspace(&file, &device, &queue, &policy, &server);
    let a_root = a.root_layer_snapshot().unwrap();
    let b_root = b.root_layer_snapshot().unwrap();
    let join = || MultiplayerOp::Join {
        server: server.clone(),
        session_id: descriptor.session_id.clone(),
        mount_path: "/World/Shared".into(),
        mode: idtx_behavior::multiplayer::SessionMode::CollaborativeRuntime,
    };
    // A mount is already a shared destination while its preparation worker is
    // pending. An edit must not fall back to local authoring during that gap.
    let cancelled = submit(&mut a, join());
    let holder = a.hydrator.entity_for_path("/World/Shared").unwrap();
    let rejected = submit(
        &mut a,
        MultiplayerOp::SceneSpawn {
            parent: holder.to_bits(),
            type_name: "Cube".into(),
            transform: glam::Mat4::IDENTITY.to_cols_array(),
        },
    );
    assert!(!a.behaviors.has_pending_multiplayer(rejected.ticket));
    assert_eq!(a.root_layer_snapshot().unwrap(), a_root);
    assert!(
        a.service
            .prim_at_path(&format!("/World/Shared/Spawn_{}", rejected.ticket))
            .is_none()
    );
    // Leave must retain the preparation job until its newly admitted membership
    // has been cleaned up. Only then may a login behavior revoke credentials.
    let cancelled_leave = submit(&mut a, MultiplayerOp::Leave);
    assert!(a.behaviors.has_pending_multiplayer(cancelled_leave.ticket));
    assert!(!a.behaviors.has_pending_multiplayer(cancelled.ticket));
    pump_until(&mut a, &mut b, |a, _| {
        !a.behaviors.has_pending_multiplayer(cancelled_leave.ticket)
    });
    success(&mut a, &cancelled_leave);
    assert!(a.multiplayer.domain.is_none());
    assert!(a.multiplayer.joining_mount.is_none());
    let a_join = submit(&mut a, join());
    let b_join = submit(&mut b, join());
    pump_until(&mut a, &mut b, |a, b| {
        !a.behaviors.has_pending_multiplayer(a_join.ticket)
            && !b.behaviors.has_pending_multiplayer(b_join.ticket)
    });
    success(&mut a, &a_join);
    success(&mut b, &b_join);
    let ad = a.multiplayer.domain.as_ref().expect("first mounted domain");
    let bd = b
        .multiplayer
        .domain
        .as_ref()
        .expect("second mounted domain");
    assert_ne!(ad.membership.membership_id, bd.membership.membership_id);
    assert_ne!(
        ad.replica.metadata().root_identifier,
        bd.replica.metadata().root_identifier,
        "replicas must never share mutable layers"
    );
    assert!(ad.socket.is_synced() && bd.socket.is_synced());

    // Deliver the exact transient rejection that used to poison Domain::error.
    // Subsequent real Core creation/transform tickets below must still succeed.
    let mut service = std::mem::take(&mut a.multiplayer);
    let domain = service.domain.as_mut().unwrap();
    let received = Instant::now();
    domain.pose_publisher.sent(PosePublisher::request_id(1, 1), 1, received);
    domain.presence_result(&mut a, &json!({"type":"presence.result", "request_id":"pose:1:1",
        "ok":false, "error":"rate_limited"}), received);
    assert!(domain.error.is_none(), "transient presence throttling cannot fail the shared scene");
    assert_eq!(domain.pose_publisher.state(), "throttled");
    assert!(!domain.pose_publisher.ready(received));
    a.multiplayer = service;

    let before: std::collections::HashSet<_> = a
        .hydrator
        .world_mut()
        .query::<&idtx_scene::PrimNode>()
        .iter(a.hydrator.world())
        .map(|node| node.path.clone())
        .collect();
    let parent = a
        .hydrator
        .entity_for_path("/World/Shared")
        .unwrap()
        .to_bits();
    let spawn = submit(
        &mut a,
        MultiplayerOp::SceneSpawn {
            parent,
            type_name: "Cube".into(),
            transform: glam::Mat4::from_translation(glam::vec3(1.0, 2.0, 3.0)).to_cols_array(),
        },
    );
    pump_until(&mut a, &mut b, |a, _| {
        !a.behaviors.has_pending_multiplayer(spawn.ticket)
    });
    success(&mut a, &spawn);
    let created = a
        .hydrator
        .world_mut()
        .query::<&idtx_scene::PrimNode>()
        .iter(a.hydrator.world())
        .find(|node| node.path.starts_with("/World/Shared/") && !before.contains(&node.path))
        .expect("ready created prim is hydrated")
        .path
        .clone();
    pump_until(&mut a, &mut b, |_, b| {
        b.hydrator.entity_for_path(&created).is_some()
    });
    let target = a.hydrator.entity_for_path(&created).unwrap().to_bits();
    let expected = glam::Mat4::from_scale_rotation_translation(
        glam::Vec3::splat(1.5),
        glam::Quat::from_rotation_y(0.37),
        glam::vec3(-2.0, 1.0, 4.0),
    )
    .to_cols_array();
    let edit = submit(
        &mut a,
        MultiplayerOp::SceneTransform {
            target,
            transform: expected,
        },
    );
    pump_until(&mut a, &mut b, |a, _| {
        !a.behaviors.has_pending_multiplayer(edit.ticket)
    });
    success(&mut a, &edit);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        a.tick().unwrap();
        b.tick().unwrap();
        let first = a.get_local_transform_f64(&created).unwrap();
        let second = b.get_local_transform_f64(&created).unwrap();
        let close = |matrix: [f64; 16]| {
            matrix
                .iter()
                .zip(expected)
                .all(|(a, b)| (*a - f64::from(b)).abs() < 0.0001)
        };
        if close(first) && close(second) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "both authoritative replicas must converge"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        a.root_layer_snapshot().unwrap(),
        a_root,
        "shared edits must not enter the local saved workspace"
    );
    assert_eq!(b.root_layer_snapshot().unwrap(), b_root);
    assert!(
        a.service
            .author_session_transform(
                "/World",
                glam::Mat4::IDENTITY.to_cols_array().map(f64::from)
            )
            .is_err(),
        "native ancestor write must be denied"
    );
    let a_leave = submit(&mut a, MultiplayerOp::Leave);
    let b_leave = submit(&mut b, MultiplayerOp::Leave);
    pump_until(&mut a, &mut b, |a, b| {
        !a.behaviors.has_pending_multiplayer(a_leave.ticket)
            && !b.behaviors.has_pending_multiplayer(b_leave.ticket)
    });
    success(&mut a, &a_leave);
    success(&mut b, &b_leave);
    assert!(a.multiplayer.domain.is_none() && b.multiplayer.domain.is_none());
    assert!(a.hydrator.entity_for_path("/World/Shared").is_some());
    assert!(a.hydrator.entity_for_path(&created).is_none());
    let (core, id) = cleanup.0.take().unwrap();
    core.end_session(&id)
        .expect("delete only this test session");
}
