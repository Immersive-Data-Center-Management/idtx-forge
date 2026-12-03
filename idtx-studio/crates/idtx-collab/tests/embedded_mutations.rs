//! Canonical result correlation across the real WebSocket boundary.
use idtx_collab::{
    client::{CollabClient, MutationStatus, RemoteEdit, RemoteWorldTransform},
    proto::{self, BaseMessage, base_message},
};
use idtx_net_guard::NetworkPolicy;
use prost::Message as _;
use std::{
    net::TcpListener,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn frame(payload: base_message::Payload, id: u64, seq: u64, member: &str) -> tungstenite::Message {
    let bytes = BaseMessage {
        session_id: Some("session".into()),
        request_id: id,
        server_seq: seq,
        payload: Some(payload),
        origin_membership_id: member.into(),
        epoch: "epoch-1".into(),
    }
    .encode_to_vec();
    tungstenite::Message::Binary(bytes.into())
}
fn ack(id: u64, seq: u64) -> tungstenite::Message {
    frame(
        base_message::Payload::Ack(proto::Ack {
            ok: true,
            ..Default::default()
        }),
        id,
        seq,
        "mine",
    )
}
fn next(client: &CollabClient) -> RemoteEdit {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(edit) = client.next_inbound() {
            return edit;
        }
        assert!(Instant::now() < deadline, "expected canonical edit");
        thread::sleep(Duration::from_millis(2));
    }
}
fn result(client: &CollabClient) -> idtx_collab::client::MutationResult {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let results = client.drain_mutation_results();
        if !results.is_empty() {
            assert_eq!(results.len(), 1);
            return results.into_iter().next().unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "expected terminal mutation result"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn shared_mutation_results_require_own_canonical_application() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    idtx_auth::set_bearer_token_for_origins(&[origin.clone()], "synthetic-mutation-token").unwrap();
    let (stop, stopped) = mpsc::sync_channel(1);
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut socket = tungstenite::accept(stream).unwrap();
        socket
            .send(frame(
                base_message::Payload::Handshake(proto::Handshake {
                    membership_id: "mine".into(),
                    epoch: "epoch-1".into(),
                    mode: "collaborative_runtime".into(),
                    profile: "embedded-v1".into(),
                    ..Default::default()
                }),
                0,
                0,
                "",
            ))
            .unwrap();
        socket
            .send(frame(
                base_message::Payload::SnapshotComplete(proto::SnapshotComplete::default()),
                0,
                0,
                "",
            ))
            .unwrap();
        let tungstenite::Message::Binary(bytes) = socket.read().unwrap() else {
            panic!("expected create request")
        };
        let create = BaseMessage::decode(bytes).unwrap();
        let Some(base_message::Payload::CreatePrim(request)) = create.payload else {
            panic!("expected create")
        };
        assert!(
            request.world_transform.is_some(),
            "initial placement is part of the create transaction"
        );
        let broadcast = |name: &str| {
            base_message::Payload::CreatePrimBroadcast(proto::CreatePrimBroadcast {
                parent_path: request.parent_path.clone(),
                prim_name: name.into(),
                r#type: request.r#type,
                world_transform: request
                    .world_transform
                    .clone()
                    .map(|transform| match transform {
                        proto::create_prim_request::WorldTransform::Matrix(matrix) => {
                            proto::create_prim_broadcast::WorldTransform::Matrix(matrix)
                        }
                        proto::create_prim_request::WorldTransform::Seperate(separate) => {
                            proto::create_prim_broadcast::WorldTransform::Seperate(separate)
                        }
                    }),
                ..Default::default()
            })
        };
        socket
            .send(frame(broadcast("PeerCube"), create.request_id, 1, "peer"))
            .unwrap();
        socket
            .send(frame(
                broadcast("CanonicalCube"),
                create.request_id,
                2,
                "mine",
            ))
            .unwrap();
        socket.send(ack(create.request_id, 2)).unwrap();

        let tungstenite::Message::Binary(bytes) = socket.read().unwrap() else {
            panic!("expected transform request")
        };
        let transform = BaseMessage::decode(bytes).unwrap();
        let Some(base_message::Payload::XformUpdate(update)) = transform.payload else {
            panic!("expected transform")
        };
        assert_eq!(update.prim_path, "/World/CanonicalCube");
        socket
            .send(frame(
                base_message::Payload::XformBroadcast(proto::TransformBroadcast {
                    client_id: "mine".into(),
                    update: Some(update),
                }),
                transform.request_id,
                3,
                "mine",
            ))
            .unwrap();
        socket.send(ack(transform.request_id, 3)).unwrap();

        let tungstenite::Message::Binary(bytes) = socket.read().unwrap() else {
            panic!("expected active request")
        };
        let active = BaseMessage::decode(bytes).unwrap();
        assert!(matches!(
            active.payload,
            Some(base_message::Payload::SetPrimActive(_))
        ));
        // Core answers an already-active prim with a successful Ack and no echo.
        socket.send(ack(active.request_id, 3)).unwrap();
        let tungstenite::Message::Binary(bytes) = socket.read().unwrap() else {
            panic!("expected attribute request")
        };
        let attributes = BaseMessage::decode(bytes).unwrap();
        let Some(base_message::Payload::SetPrimAttributes(request)) = attributes.payload else {
            panic!("expected attributes")
        };
        socket
            .send(frame(
                base_message::Payload::SetPrimAttributesBroadcast(
                    proto::SetPrimAttributesBroadcast {
                        prim_path: request.prim_path.clone(),
                        attributes: vec![request.attributes[0].clone()],
                    },
                ),
                attributes.request_id,
                4,
                "mine",
            ))
            .unwrap();
        socket
            .send(frame(
                base_message::Payload::SetPrimAttributesAck(proto::SetPrimAttributesAck {
                    prim_path: request.prim_path,
                    failed: vec![proto::AttributeError {
                        name: "customAttr".into(),
                        reason: proto::AttributeFailureReason::ContentPolicy as i32,
                        detail: "outside embedded content policy".into(),
                    }],
                }),
                attributes.request_id,
                4,
                "mine",
            ))
            .unwrap();
        let tungstenite::Message::Binary(bytes) = socket.read().unwrap() else {
            panic!("expected API-schema request")
        };
        let schemas = BaseMessage::decode(bytes).unwrap();
        let Some(base_message::Payload::SetPrimApiSchemas(request)) = schemas.payload else {
            panic!("expected API-schema payload")
        };
        assert_eq!(request.operations[0].r#type, proto::ApiSchemaListOpType::Appended as i32);
        socket.send(frame(
            base_message::Payload::SetPrimApiSchemasBroadcast(proto::SetPrimApiSchemasBroadcast {
                prim_path: request.prim_path.clone(), operations: request.operations, replace: false,
            }), schemas.request_id, 5, "mine",
        )).unwrap();
        socket.send(frame(
            base_message::Payload::SetPrimApiSchemasAck(proto::SetPrimApiSchemasAck {
                prim_path: request.prim_path, failed: Vec::new(),
            }), schemas.request_id, 5, "mine",
        )).unwrap();
        stopped.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let policy = NetworkPolicy::new(true, vec!["127.0.0.1".into()])
        .with_private_hosts(vec!["127.0.0.1".into()]);
    let client = CollabClient::connect_shared_policy(
        &format!("ws://{address}/ws?sid=session&membership_id=mine"),
        "session",
        policy,
    )
    .unwrap();
    let barrier = next(&client);
    assert!(client.acknowledge_inbound(&barrier));
    let placement = RemoteWorldTransform::Separate {
        translation: [3., 4., 5.],
        rotation_deg: [0.; 3],
        scale: [1.; 3],
    };
    let ticket = client
        .send_create_prim_tracked("/World", "Cube", Some(placement.clone()))
        .unwrap();
    assert!(
        client
            .send_transform_tracked("/World", placement.clone())
            .is_none(),
        "root is protected"
    );
    let peer = next(&client);
    assert_eq!(peer.origin_membership_id, "peer");
    assert_eq!(peer.request_id, ticket);
    assert!(client.acknowledge_inbound(&peer));
    assert!(
        client.drain_mutation_results().is_empty(),
        "peer request IDs cannot complete our ticket"
    );
    let own = next(&client);
    assert_eq!(own.prim_path, "/World/CanonicalCube");
    assert!(
        client.drain_mutation_results().is_empty(),
        "receipt is not local application"
    );
    assert!(client.acknowledge_inbound(&own));
    let created = result(&client);
    assert_eq!(created.request_id, ticket);
    assert_eq!(created.prim_path.as_deref(), Some("/World/CanonicalCube"));
    assert_eq!(created.status, MutationStatus::Applied);

    let moved = client
        .send_transform_tracked(created.prim_path.as_deref().unwrap(), placement)
        .unwrap();
    let echo = next(&client);
    assert!(client.drain_mutation_results().is_empty());
    assert!(client.acknowledge_inbound(&echo));
    assert_eq!(result(&client).request_id, moved);
    let active = client
        .send_set_prim_active_tracked("/World/CanonicalCube", true)
        .unwrap();
    assert_eq!(result(&client).request_id, active);
    let attribute = |name: &str| proto::PrimAttribute {
        name: name.into(),
        type_name: "double".into(),
        value: Some(proto::AttributeValue {
            doubles: vec![2.0],
            ..Default::default()
        }),
    };
    let attributes = client
        .send_attributes(
            "/World/CanonicalCube",
            vec![attribute("size"), attribute("customAttr")],
        )
        .unwrap();
    let echo = next(&client);
    assert!(client.drain_mutation_results().is_empty());
    assert!(client.acknowledge_inbound(&echo));
    let changed = result(&client);
    assert_eq!(changed.request_id, attributes);
    assert!(
        matches!(changed.status, MutationStatus::Partial { failed } if failed.len() == 1
        && failed[0].reason == proto::AttributeFailureReason::ContentPolicy as i32)
    );
    let schemas = client.send_api_schemas_tracked("/World/CanonicalCube", vec![proto::ApiSchemaListOperation {
        r#type: proto::ApiSchemaListOpType::Appended as i32,
        schemas: vec!["IdtxCollisionBodyAPI".into()],
    }]).unwrap();
    let echo = next(&client);
    assert_eq!(echo.origin_membership_id, "mine");
    assert_eq!(echo.epoch, "epoch-1");
    assert!(matches!(&echo.kind, idtx_collab::client::RemoteEditKind::SetApiSchemas { operations, .. }
        if operations[0].schemas == ["IdtxCollisionBodyAPI"]));
    assert!(client.drain_mutation_results().is_empty());
    assert!(client.acknowledge_inbound(&echo));
    let applied = result(&client);
    assert_eq!(applied.request_id, schemas);
    assert_eq!(applied.status, MutationStatus::Applied);
    assert!(
        client.operation_journal().is_empty(),
        "accepted operations release their flow-control budget"
    );
    assert!(
        client.begin_commit().is_err(),
        "embedded source publication requires the explicit conditional API"
    );
    stop.send(()).unwrap();
    client.close();
    server.join().unwrap();
    idtx_auth::clear_origin(&origin).unwrap();
}
