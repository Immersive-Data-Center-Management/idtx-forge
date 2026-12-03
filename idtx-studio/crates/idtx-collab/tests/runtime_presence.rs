//! The presence channel shares the socket, but never the USD revision journal.
use idtx_collab::{
    client::CollabClient,
    proto::{BaseMessage, SnapshotComplete, base_message},
};
use idtx_net_guard::NetworkPolicy;
use prost::Message as _;
use serde_json::{Value, json};
use std::{
    net::TcpListener,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[test]
fn presence_is_independent_of_snapshot_application_and_edit_journal() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    idtx_auth::set_bearer_token_for_origins(&[origin.clone()], "synthetic-presence-token").unwrap();
    let (sent, received) = mpsc::sync_channel(1);
    let (stop, stopped) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut socket = tungstenite::accept(stream).unwrap();
        socket
            .send(tungstenite::Message::Text(
                json!({"type":"collaboration.handshake",
            "mode":"collaborative_runtime", "membership_id":"member-1",
            "presence":{"participant_id":"member-1","incarnation":7}})
                .to_string()
                .into(),
            ))
            .unwrap();
        socket
            .send(tungstenite::Message::Binary(
                BaseMessage {
                    session_id: Some("presence-test".into()),
                    request_id: 0,
                    server_seq: 42,
                    payload: Some(base_message::Payload::SnapshotComplete(SnapshotComplete::default())),
                    ..Default::default()
                }
                .encode_to_vec()
                .into(),
            ))
            .unwrap();
        let frame = socket.read().unwrap();
        let tungstenite::Message::Text(text) = frame else {
            panic!("presence must use a JSON text frame")
        };
        let frame: Value = serde_json::from_str(&text).unwrap();
        sent.send(frame).unwrap();
        socket
            .send(tungstenite::Message::Text(
                json!({"type":"presence.pose",
            "participant_id":"peer", "incarnation":8,"generation":1,"sequence":500,
            "nodes":{"head":{"position":[1,2,3],"rotation":[0,0,0,1]}}})
                .to_string()
                .into(),
            ))
            .unwrap();
        stopped.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let policy = NetworkPolicy::new(true, vec!["127.0.0.1".into()])
        .with_private_hosts(vec!["127.0.0.1".into()]);
    let client =
        CollabClient::connect_shared_policy(&format!("ws://{address}"), "presence-test", policy)
            .unwrap();
    assert!(
        !client.send_presence(json!({"type":"presence.activate","incarnation":7,"generation":1}))
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let barrier = loop {
        if let Some(edit) = client.next_inbound() {
            break edit;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    };
    assert!(!client.is_synced());
    assert_eq!(client.applied_seq(), 0);
    let handshake = client.drain_presence();
    assert_eq!(handshake[0]["presence"]["incarnation"], 7);
    assert!(client.acknowledge_inbound(&barrier));
    assert!(
        client.send_presence(json!({"type":"presence.activate","incarnation":7,"generation":1}))
    );
    assert!(!client.send_presence(json!({"type":"arbitrary.protocol"})));
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)).unwrap()["type"],
        "presence.activate"
    );
    let pose = loop {
        let frames = client.drain_presence();
        if !frames.is_empty() {
            break frames;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(pose[0]["sequence"], 500);
    assert_eq!(client.applied_seq(), 42);
    assert!(client.operation_journal().is_empty());
    assert!(client.next_inbound().is_none());
    assert!(!client.owns_session());
    stop.send(()).unwrap();
    client.close();
    worker.join().unwrap();
    idtx_auth::clear_origin(&origin).unwrap();
}

#[test]
fn runtime_socket_rejects_loopback_without_explicit_private_host_grant() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{address}");
    idtx_auth::set_bearer_token_for_origins(&[origin.clone()], "synthetic-policy-token").unwrap();
    let client = CollabClient::connect_shared_policy(
        &format!("ws://{address}"),
        "denied",
        NetworkPolicy::new(true, vec!["127.0.0.1".into()]),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while client.is_connected() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    assert!(client.drain_events().iter().any(|event| matches!(event,
        idtx_collab::client::CollabEvent::Error { code, .. } if code == "connect_failed")));
    assert!(
        listener.accept().is_err(),
        "denied address must not receive a TCP connection"
    );
    client.close();
    idtx_auth::clear_origin(&origin).unwrap();
}
