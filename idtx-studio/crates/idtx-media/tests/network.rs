#![cfg(feature = "net")]
use idtx_media::{abi::*, Client, ErrorCode, FakeBackend, HttpRequest, Limits, MediaService};
use std::{net::TcpListener, sync::mpsc, thread, time::{Duration, Instant}};

fn fixture() -> (MediaService, Client) {
    let service = MediaService::start(FakeBackend::default());
    let policy = idtx_net_guard::NetworkPolicy::new(true, vec!["127.0.0.1".into()])
        .with_private_hosts(vec!["127.0.0.1".into()]);
    let client = service.register(policy, Limits::default()).unwrap().worker();
    (service, client)
}
fn wait<T>(mut read: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = read() { return result; }
        assert!(Instant::now() < deadline, "fixture deadline");
        thread::sleep(Duration::from_millis(2));
    }
}
fn buffer(client: &Client, bytes: &[u8]) -> BufferRange {
    let id = client.buffer_create(bytes.len()).unwrap();
    for (index, chunk) in bytes.chunks(MAX_COPY_BYTES).enumerate() {
        client.buffer_write(id, index * MAX_COPY_BYTES, chunk).unwrap();
    }
    client.buffer_seal(id).unwrap();
    BufferRange { buffer: id, offset: 0, length: bytes.len() as u32 }
}
fn read(client: &Client, range: BufferRange) -> Vec<u8> {
    let mut bytes = vec![0; range.length as usize];
    for (index, chunk) in bytes.chunks_mut(MAX_COPY_BYTES).enumerate() {
        wait(|| client.buffer_read(BufferRange { offset: range.offset + (index * MAX_COPY_BYTES) as u32,
            length: chunk.len() as u32, ..range }, chunk).ok());
    }
    bytes
}

#[test]
fn http_retained_ranges_and_cancellation_do_not_depend_on_frame_dispatch() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/binary", server.server_addr());
    let (started, receiving) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let server_thread = thread::spawn(move || {
        let mut request = server.recv().unwrap();
        let mut body = Vec::new();
        request.as_reader().read_to_end(&mut body).unwrap();
        request.respond(tiny_http::Response::from_data(body)).unwrap();
        let request = server.recv().unwrap();
        started.send(()).unwrap();
        blocked.recv().unwrap();
        let _ = request.respond(tiny_http::Response::from_string("late"));
    });
    let (service, client) = fixture();
    let bytes: Vec<_> = (0..100_000).map(|i| (i % 251) as u8).collect();
    let body = buffer(&client, &bytes);
    let request = client.http_request(HttpRequest::new("POST", &url, "application/octet-stream", body).unwrap()).unwrap();
    client.buffer_release(body.buffer).unwrap();
    let result = wait(|| client.http_result(request).ok().filter(|r| r.state == FINISHED || r.state == FAILED));
    assert_eq!((result.state, result.status, result.error), (FINISHED, 200, 0));
    assert_eq!(read(&client, result.body), bytes);
    client.http_cancel(request, true).unwrap();
    assert_eq!(read(&client, result.body), bytes, "body lifetime is independent of the ticket");
    client.buffer_release(result.body.buffer).unwrap();

    let pending = client.http_request(HttpRequest::new("GET", &url, "", BufferRange::default()).unwrap()).unwrap();
    receiving.recv_timeout(Duration::from_secs(5)).unwrap();
    client.http_cancel(pending, false).unwrap();
    assert_eq!(client.http_result(pending).unwrap().error, ErrorCode::Cancelled.as_u32());
    // The peer is still blocked. Controls and independent frame handoffs advance.
    for _ in 0..100 { service.begin_frame(); assert!(client.charge(32).is_ok()); }
    release.send(()).unwrap();
    client.http_cancel(pending, true).unwrap();
    client.retire(); service.shutdown(); server_thread.join().unwrap();
}

#[test]
fn websocket_preserves_large_fragmented_binary_and_text_messages_and_closes() {
    use tungstenite::{Message, protocol::{frame::{Frame, coding::{Data, OpCode}}}};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/relay?room=portable", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        ws.send(Message::Frame(Frame::message(vec![7; 50_000], OpCode::Data(Data::Binary), false))).unwrap();
        ws.send(Message::Ping(vec![1, 2, 3].into())).unwrap();
        ws.send(Message::Frame(Frame::message(vec![8; 50_000], OpCode::Data(Data::Continue), true))).unwrap();
        ws.send(Message::Text("ready".into())).unwrap();
        loop {
            let message = ws.read().unwrap();
            if message.is_binary() { assert_eq!(message.into_data().as_ref(), &[4, 5, 6]); break; }
        }
        let _ = ws.close(None);
    });
    let (service, client) = fixture();
    let socket = client.socket_connect(&url).unwrap();
    wait(|| client.socket_status(socket).ok().filter(|s| s.state == RUNNING));
    let first = wait(|| client.socket_receive(socket).ok());
    assert_eq!(first.kind, MESSAGE_BINARY);
    let bytes = read(&client, first.range);
    assert_eq!(bytes.len(), 100_000);
    assert!(bytes[..50_000].iter().all(|&b| b == 7));
    assert!(bytes[50_000..].iter().all(|&b| b == 8));
    client.buffer_release(first.range.buffer).unwrap();
    let second = wait(|| client.socket_receive(socket).ok());
    assert_eq!(second.kind, MESSAGE_TEXT);
    assert_eq!(read(&client, second.range), b"ready");
    client.buffer_release(second.range.buffer).unwrap();
    let outgoing = buffer(&client, &[4, 5, 6]);
    client.socket_send(socket, SocketMessage { range: outgoing, kind: MESSAGE_BINARY, reserved: 0 }).unwrap();
    client.buffer_release(outgoing.buffer).unwrap();
    wait(|| client.socket_status(socket).ok().filter(|s| s.state == FINISHED));
    client.socket_close(socket, true).unwrap();
    client.retire(); service.shutdown(); server.join().unwrap();
}

#[test]
fn destinations_and_oversize_messages_are_explicit_failures() {
    let (service, client) = fixture();
    let denied = service.register(Default::default(), Limits::default()).unwrap();
    let socket = denied.socket_connect("ws://127.0.0.1:1/private").unwrap();
    let result = wait(|| denied.socket_status(socket).ok().filter(|s| s.state == FAILED));
    assert_eq!(result.error, ErrorCode::CapabilityDenied.as_u32());
    denied.retire();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/large", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let _ = ws.send(tungstenite::Message::Binary(vec![0; MAX_MESSAGE_BYTES + 1].into()));
    });
    let socket = client.socket_connect(&url).unwrap();
    let result = wait(|| client.socket_status(socket).ok().filter(|s| s.state == FAILED));
    assert_eq!(result.error, ErrorCode::SizeLimit.as_u32());
    assert_eq!(client.buffer_create(MAX_BUFFER_BYTES + 1), Err(ErrorCode::SizeLimit));
    client.retire(); service.shutdown(); server.join().unwrap();
}
