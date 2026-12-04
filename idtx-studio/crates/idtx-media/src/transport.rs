#![cfg_attr(not(feature = "net"), allow(dead_code))]
use super::*;

const SOCKET_QUEUE: usize = 4;

#[derive(Clone, Copy)]
struct Text<const N: usize> { bytes: [u8; N], length: usize }
impl<const N: usize> Text<N> {
    fn new(value: &str) -> Result<Self> {
        if value.len() > N { return Err(ErrorCode::SizeLimit); }
        let mut text = Self { bytes: [0; N], length: value.len() };
        text.bytes[..value.len()].copy_from_slice(value.as_bytes());
        Ok(text)
    }
    fn as_str(&self) -> &str { std::str::from_utf8(&self.bytes[..self.length]).unwrap_or("") }
}

/// Small request header; body bytes stay in the host pool while queued.
#[derive(Clone, Copy)]
pub struct HttpRequest {
    method: Text<16>, url: Text<MAX_URL_BYTES>, content_type: Text<128>, pub body: BufferRange,
}
impl HttpRequest {
    pub fn new(method: &str, url: &str, content_type: &str, body: BufferRange) -> Result<Self> {
        if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) { return Err(ErrorCode::InvalidArgument); }
        Ok(Self { method: Text::new(method)?, url: Text::new(url)?, content_type: Text::new(content_type)?, body })
    }
}
struct HttpSlot {
    id: AtomicU64, owner: AtomicU64, request: Slot<Option<HttpRequest>>, result: Slot<BufferedHttpResult>,
    cancelled: AtomicBool, released: AtomicBool, working: AtomicBool, delivered: AtomicBool,
}
struct Socket {
    id: AtomicU64, owner: AtomicU64, url: Slot<Text<MAX_URL_BYTES>>, state: AtomicU32,
    error: AtomicU32, closing: AtomicBool, released: AtomicBool, sent: AtomicU64,
    close_code: AtomicU32, send: Queue<SocketMessage>, receive: Queue<SocketMessage>,
}
pub(crate) struct Transport { http: Box<[HttpSlot]>, sockets: Box<[Socket]> }
impl Transport {
    pub fn new() -> Self {
        Self {
            http: (0..MAX_HTTP_REQUESTS).map(|_| HttpSlot { id: AtomicU64::new(0), owner: AtomicU64::new(0),
                request: Slot::new(None), result: Slot::new(Default::default()), cancelled: AtomicBool::new(false),
                released: AtomicBool::new(false), working: AtomicBool::new(false), delivered: AtomicBool::new(false) }).collect(),
            sockets: (0..MAX_SOCKETS).map(|_| Socket { id: AtomicU64::new(0), owner: AtomicU64::new(0),
                url: Slot::new(Text::new("").unwrap()), state: AtomicU32::new(0), error: AtomicU32::new(0),
                closing: AtomicBool::new(false), released: AtomicBool::new(false), sent: AtomicU64::new(0),
                close_code: AtomicU32::new(0), send: Queue::new(SOCKET_QUEUE), receive: Queue::new(SOCKET_QUEUE) }).collect(),
        }
    }
    pub fn has_owner(&self, owner: u64) -> bool {
        self.http.iter().any(|s| s.id.load(Ordering::Acquire) != 0 && s.owner.load(Ordering::Acquire) == owner)
            || self.sockets.iter().any(|s| s.id.load(Ordering::Acquire) != 0 && s.owner.load(Ordering::Acquire) == owner)
    }
    fn socket(&self, owner: u64, id: u64) -> Result<&Socket> {
        self.sockets.get(index(id)).filter(|s| id != 0 && s.id.load(Ordering::Acquire) == id
            && s.owner.load(Ordering::Acquire) == owner && !s.released.load(Ordering::Acquire)).ok_or(ErrorCode::StaleHandle)
    }
    fn request(&self, owner: u64, id: u64) -> Result<&HttpSlot> {
        self.http.get(index(id)).filter(|s| id != 0 && s.id.load(Ordering::Acquire) == id
            && s.owner.load(Ordering::Acquire) == owner && !s.released.load(Ordering::Acquire)).ok_or(ErrorCode::StaleHandle)
    }
}

impl Client {
    pub fn http_request(&self, request: HttpRequest) -> Result<u64> {
        let _access = self.owner_guard()?;
        if request.body.buffer == 0 && (request.body.offset != 0 || request.body.length != 0) { return Err(ErrorCode::InvalidArgument); }
        if !cfg!(feature = "net") { return Err(ErrorCode::Unsupported); }
        for (i, slot) in self.shared.transport.http.iter().enumerate() {
            let Some(mut stored) = slot.request.try_get() else { continue };
            if slot.id.load(Ordering::Acquire) != 0 { continue; }
            let Some(mut result) = slot.result.try_get() else { continue };
            if request.body.buffer != 0 { self.shared.buffers.retain(self.owner, request.body, true)?; }
            let id = identity(&self.shared.next, i)?;
            *stored = Some(request);
            *result = BufferedHttpResult { state: ACCEPTED, ..Default::default() };
            slot.owner.store(self.owner, Ordering::Relaxed);
            slot.cancelled.store(false, Ordering::Relaxed);
            slot.released.store(false, Ordering::Relaxed);
            slot.working.store(false, Ordering::Relaxed);
            slot.delivered.store(false, Ordering::Relaxed);
            slot.id.store(id, Ordering::Release);
            return Ok(id);
        }
        Err(ErrorCode::WouldBlock)
    }
    /// Result is retained until explicit request release; its response body has a
    /// separate guest reference and lifetime. Polling never consumes it.
    pub fn http_result(&self, id: u64) -> Result<BufferedHttpResult> {
        let _access = self.owner_guard()?;
        let s = self.shared.transport.request(self.owner, id)?;
        if s.cancelled.load(Ordering::Acquire) {
            return Ok(BufferedHttpResult { state: STOPPED, error: ErrorCode::Cancelled.as_u32(), ..Default::default() });
        }
        let result = s.result.try_get().ok_or(ErrorCode::WouldBlock)?;
        if result.body.buffer != 0 && !s.delivered.load(Ordering::Acquire) {
            self.shared.buffers.receive(self.owner, result.body.buffer)?;
            s.delivered.store(true, Ordering::Release);
        }
        Ok(*result)
    }
    pub fn http_cancel(&self, id: u64, release: bool) -> Result<()> {
        let _access = self.owner_guard()?;
        let s = self.shared.transport.request(self.owner, id)?;
        s.cancelled.store(true, Ordering::Release);
        if release { s.released.store(true, Ordering::Release); }
        Ok(())
    }
    pub fn socket_connect(&self, url: &str) -> Result<u64> {
        let _access = self.owner_guard()?;
        if !cfg!(feature = "net") { return Err(ErrorCode::Unsupported); }
        let url = Text::new(url)?;
        for (i, s) in self.shared.transport.sockets.iter().enumerate() {
            let Some(mut stored) = s.url.try_get() else { continue };
            if s.id.load(Ordering::Acquire) != 0 { continue; }
            let id = identity(&self.shared.next, i)?;
            *stored = url;
            s.owner.store(self.owner, Ordering::Relaxed);
            s.closing.store(false, Ordering::Relaxed); s.released.store(false, Ordering::Relaxed);
            s.error.store(0, Ordering::Relaxed); s.close_code.store(0, Ordering::Relaxed); s.sent.store(0, Ordering::Relaxed);
            s.state.store(ACCEPTED, Ordering::Release); s.id.store(id, Ordering::Release);
            return Ok(id);
        }
        Err(ErrorCode::SizeLimit)
    }
    pub fn socket_status(&self, id: u64) -> Result<SocketStatus> {
        let _access = self.owner_guard()?;
        let s = self.shared.transport.socket(self.owner, id)?;
        Ok(SocketStatus { state: if s.closing.load(Ordering::Acquire) { STOPPED } else { s.state.load(Ordering::Acquire) },
            error: s.error.load(Ordering::Acquire), send_capacity: (SOCKET_QUEUE - s.send.len().unwrap_or(SOCKET_QUEUE)) as u32,
            received_messages: s.receive.len().unwrap_or(0) as u32, sent_messages: s.sent.load(Ordering::Relaxed),
            close_code: s.close_code.load(Ordering::Acquire), reserved: 0 })
    }
    pub fn socket_send(&self, id: u64, message: SocketMessage) -> Result<()> {
        let _access = self.owner_guard()?;
        let s = self.shared.transport.socket(self.owner, id)?;
        if s.closing.load(Ordering::Acquire) || s.state.load(Ordering::Acquire) != RUNNING { return Err(ErrorCode::WouldBlock); }
        if message.reserved != 0 || !matches!(message.kind, MESSAGE_TEXT | MESSAGE_BINARY) { return Err(ErrorCode::InvalidArgument); }
        if message.range.length as usize > MAX_MESSAGE_BYTES { return Err(ErrorCode::SizeLimit); }
        self.shared.buffers.retain(self.owner, message.range, true)?;
        if !s.send.push(message) {
            let _ = self.shared.buffers.release(self.owner, message.range.buffer, true);
            return Err(ErrorCode::WouldBlock);
        }
        Ok(())
    }
    pub fn socket_receive(&self, id: u64) -> Result<SocketMessage> {
        let _access = self.owner_guard()?;
        let s = self.shared.transport.socket(self.owner, id)?;
        s.receive.pop_with(|msg| self.shared.buffers.receive(self.owner, msg.range.buffer))?.ok_or(ErrorCode::WouldBlock)
    }
    pub fn socket_close(&self, id: u64, release: bool) -> Result<()> {
        let _access = self.owner_guard()?;
        let s = self.shared.transport.socket(self.owner, id)?;
        s.closing.store(true, Ordering::Release);
        if release { s.released.store(true, Ordering::Release); }
        Ok(())
    }
}

pub(crate) fn start_workers(shared: &Arc<Shared>) {
    #[cfg(feature = "net")]
    for partition in 0..2 {
        let shared = shared.clone();
        std::thread::Builder::new().name(format!("idtx-media-io-{partition}")).spawn(move || net::run(shared, partition))
            .expect("bounded media I/O executor");
    }
    #[cfg(not(feature = "net"))]
    let _ = shared;
}

#[cfg(feature = "net")]
mod net {
    use super::*;
    use std::io::{Read, Write, ErrorKind};
    use std::net::TcpStream;
    use tungstenite::{Message, WebSocket, stream::MaybeTlsStream, client::IntoClientRequest};

    struct BoundedIo {
        stream: TcpStream,
        handshake_deadline: Option<Instant>,
        read_bytes: usize,
        write_bytes: usize,
    }
    impl BoundedIo {
        fn allowance(&self, remaining: usize) -> std::io::Result<usize> {
            if let Some(deadline) = self.handshake_deadline {
                let time = deadline.saturating_duration_since(Instant::now());
                if time.is_zero() { return Err(std::io::Error::from(ErrorKind::TimedOut)); }
                self.stream.set_read_timeout(Some(time))?;
                self.stream.set_write_timeout(Some(time))?;
                Ok(usize::MAX)
            } else if remaining == 0 { Err(std::io::Error::from(ErrorKind::WouldBlock)) }
            else { Ok(remaining) }
        }
        fn period(&mut self) { self.read_bytes = 16 * 1024; self.write_bytes = 16 * 1024; }
    }
    impl Read for BoundedIo {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if out.is_empty() { return Ok(0); }
            let count = out.len().min(self.allowance(self.read_bytes)?);
            let read = self.stream.read(&mut out[..count])?;
            self.read_bytes = self.read_bytes.saturating_sub(read);
            Ok(read)
        }
    }
    impl Write for BoundedIo {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.is_empty() { return Ok(0); }
            let count = bytes.len().min(self.allowance(self.write_bytes)?);
            let written = self.stream.write(&bytes[..count])?;
            self.write_bytes = self.write_bytes.saturating_sub(written);
            Ok(written)
        }
        fn flush(&mut self) -> std::io::Result<()> { self.stream.flush() }
    }
    type Ws = WebSocket<MaybeTlsStream<BoundedIo>>;
    fn io(ws: &mut Ws) -> Result<&mut BoundedIo> {
        match ws.get_mut() { MaybeTlsStream::Plain(s) => Ok(s), MaybeTlsStream::Rustls(s) => Ok(&mut s.sock), _ => Err(ErrorCode::Unsupported) }
    }
    const TIMEOUT: Duration = Duration::from_secs(15);
    struct Connection { id: u64, ws: Ws, pending: Option<Message>, stalled: Option<Instant>, pending_sent: bool }

    fn policy(shared: &Shared, owner: u64) -> Result<Arc<idtx_net_guard::NetworkPolicy>> {
        shared.owner_slot(owner).ok_or(ErrorCode::StaleHandle)?.policy.try_get().ok_or(ErrorCode::WouldBlock)?
            .clone().ok_or(ErrorCode::StaleHandle)
    }
    fn rejection(error: idtx_net_guard::EndpointRejection) -> ErrorCode {
        if error.is_policy() { ErrorCode::CapabilityDenied } else { ErrorCode::Io }
    }
    fn connect(url: &str, policy: &idtx_net_guard::NetworkPolicy) -> Result<Ws> {
        let endpoint = idtx_net_guard::validate_websocket_endpoint(url, policy).map_err(rejection)?;
        let start = Instant::now();
        let mut connected = None;
        for address in endpoint.addresses().iter().take(4) {
            let timeout = TIMEOUT.saturating_sub(start.elapsed());
            if timeout.is_zero() { return Err(ErrorCode::Timeout); }
            if let Ok(stream) = TcpStream::connect_timeout(address, timeout) { connected = Some(stream); break; }
        }
        let stream = connected.ok_or(ErrorCode::Io)?;
        stream.set_read_timeout(Some(TIMEOUT)).map_err(|_| ErrorCode::Io)?;
        stream.set_write_timeout(Some(TIMEOUT)).map_err(|_| ErrorCode::Io)?;
        let mut request = url.into_client_request().map_err(|_| ErrorCode::InvalidArgument)?;
        // Resolve credentials against the mapped HTTP(S) origin and its effective
        // port, after reachability validation. No collaboration authority leaks in.
        if let Some(header) = idtx_auth::authorization_header_for(endpoint.url()) {
            request.headers_mut().insert("Authorization", header.parse().map_err(|_| ErrorCode::InvalidArgument)?);
        }
        let config = tungstenite::protocol::WebSocketConfig::default()
            .read_buffer_size(16 * 1024)
            .max_message_size(Some(MAX_MESSAGE_BYTES)).max_frame_size(Some(MAX_MESSAGE_BYTES))
            .write_buffer_size(0).max_write_buffer_size(MAX_MESSAGE_BYTES * 2 + 1024);
        let stream = BoundedIo { stream, handshake_deadline: Some(start + TIMEOUT), read_bytes: 0, write_bytes: 0 };
        let (mut ws, _) = tungstenite::client_tls_with_config(request, stream, Some(config), None).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::TimedOut => ErrorCode::Timeout,
            _ => ErrorCode::Io,
        })?;
        let stream = io(&mut ws)?;
        stream.stream.set_nonblocking(true).map_err(|_| ErrorCode::Io)?;
        stream.handshake_deadline = None;
        stream.period();
        Ok(ws)
    }
    fn io_error(e: tungstenite::Error) -> ErrorCode {
        match e {
            tungstenite::Error::Io(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => ErrorCode::WouldBlock,
            tungstenite::Error::Capacity(_) => ErrorCode::SizeLimit,
            tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => ErrorCode::Cancelled,
            _ => ErrorCode::Io,
        }
    }
    fn body(shared: &Shared, owner: u64, range: BufferRange) -> Result<Vec<u8>> {
        let mut bytes = vec![0; range.length as usize];
        shared.buffers.read(owner, range, &mut bytes, true)?;
        Ok(bytes)
    }
    fn received(shared: &Shared, owner: u64, bytes: &[u8]) -> Result<BufferRange> {
        // Provision sealed data with one internal credit in a single ownership
        // transaction. No hidden guest reference can be stranded on contention.
        let id = shared.create_filled(owner, bytes, MAX_OWNER_BUFFERS)?;
        Ok(BufferRange { buffer: id, offset: 0, length: bytes.len() as u32 })
    }
    fn run_request(shared: &Shared, owner: u64, request: HttpRequest) -> Result<BufferedHttpResult> {
        let policy = policy(shared, owner)?;
        let endpoint = idtx_net_guard::validate_endpoint(request.url.as_str(), &policy).map_err(rejection)?;
        let client = idtx_net_guard::locked_client(&endpoint, TIMEOUT).map_err(|_| ErrorCode::Io)?;
        let method = reqwest::Method::from_bytes(request.method.as_str().as_bytes()).map_err(|_| ErrorCode::InvalidArgument)?;
        let mut builder = client.request(method, endpoint.url()).timeout(TIMEOUT);
        if !request.content_type.as_str().is_empty() { builder = builder.header("Content-Type", request.content_type.as_str()); }
        if let Some(auth) = idtx_auth::authorization_header_for(endpoint.url()) { builder = builder.header("Authorization", auth); }
        if request.body.buffer != 0 { builder = builder.body(body(shared, owner, request.body)?); }
        let response = builder.send().map_err(|e| if e.is_timeout() { ErrorCode::Timeout } else { ErrorCode::Io })?;
        let status = u32::from(response.status().as_u16());
        let max = policy.max_response_bytes().min(MAX_BUFFER_BYTES);
        let mut bytes = Vec::with_capacity(max.min(4096));
        response.take(max as u64 + 1).read_to_end(&mut bytes).map_err(|_| ErrorCode::Io)?;
        if bytes.len() > max { return Err(ErrorCode::SizeLimit); }
        if !shared.owner_alive(owner) { return Err(ErrorCode::Cancelled); }
        Ok(BufferedHttpResult { body: received(shared, owner, &bytes)?, state: FINISHED, error: 0, status, reserved: 0 })
    }
    fn http_step(shared: &Shared, index: usize) {
        let s = &shared.transport.http[index];
        let id = s.id.load(Ordering::Acquire);
        if id == 0 { return; }
        let owner = s.owner.load(Ordering::Acquire);
        let Some(request) = s.request.try_get().and_then(|mut r| r.take()) else {
            if s.cancelled.load(Ordering::Acquire) || !shared.owner_alive(owner) {
                let Some(mut result) = s.result.try_get() else { return };
                if result.body.buffer != 0 && !s.delivered.load(Ordering::Acquire) {
                    let _ = shared.buffers.release(owner, result.body.buffer, true);
                    result.body = BufferRange::default();
                }
            }
            if (s.released.load(Ordering::Acquire) || !shared.owner_alive(owner)) && !s.working.load(Ordering::Acquire) {
                s.id.store(0, Ordering::Release);
            }
            return;
        };
        s.working.store(true, Ordering::Release);
        let result = if s.cancelled.load(Ordering::Acquire) || !shared.owner_alive(owner) { Err(ErrorCode::Cancelled) }
            else { run_request(shared, owner, request) };
        if request.body.buffer != 0 { let _ = shared.buffers.release(owner, request.body.buffer, true); }
        let mut result = result.unwrap_or_else(|error| BufferedHttpResult { state: FAILED, error: error.as_u32(), ..Default::default() });
        if s.cancelled.load(Ordering::Acquire) || !shared.owner_alive(owner) {
            if result.body.buffer != 0 { let _ = shared.buffers.release(owner, result.body.buffer, true); }
            result = BufferedHttpResult { state: STOPPED, error: ErrorCode::Cancelled.as_u32(), ..Default::default() };
        }
        // Worker-only retry on a bounded status cell; no frame ever waits for us.
        while !shared.shutdown.load(Ordering::Acquire) {
            if let Some(mut stored) = s.result.try_get() { *stored = result; break; }
            std::thread::park_timeout(Duration::from_millis(1));
        }
        s.working.store(false, Ordering::Release);
        shared.notify(owner);
    }
    fn pump(shared: &Shared, s: &Socket, connection: &mut Connection) -> Result<()> {
        io(&mut connection.ws)?.period();
        let owner = s.owner.load(Ordering::Acquire);
        // Do not read another application message until the previous one has
        // bounded buffer/receive capacity. Fragmentation and ping/pong are host
        // protocol work; no guest event payload is involved.
        for _ in 0..4 {
            if connection.pending.is_none() {
                match connection.ws.read() {
                    Ok(Message::Close(frame)) => {
                        s.close_code.store(frame.map_or(1005, |f| u16::from(f.code) as u32), Ordering::Release);
                        return Err(ErrorCode::Cancelled);
                    }
                    Ok(message @ (Message::Binary(_) | Message::Text(_))) => connection.pending = Some(message),
                    Ok(_) => continue,
                    Err(error) => match io_error(error) { ErrorCode::WouldBlock => break, e => return Err(e) },
                }
            }
            let message = connection.pending.as_ref().unwrap();
            if s.receive.len().is_none_or(|n| n == SOCKET_QUEUE) { break; }
            let data: &[u8] = match message { Message::Binary(b) => b.as_ref(), Message::Text(t) => t.as_bytes(), _ => unreachable!() };
            let range = match received(shared, owner, data) {
                Ok(range) => range,
                Err(ErrorCode::WouldBlock | ErrorCode::SizeLimit) => break,
                Err(e) => return Err(e),
            };
            let sent = s.receive.push(SocketMessage { range, kind: if message.is_text() { MESSAGE_TEXT } else { MESSAGE_BINARY }, reserved: 0 });
            if !sent { let _ = shared.buffers.release(owner, range.buffer, true); break; }
            connection.pending = None;
            shared.notify(owner);
        }
        match connection.ws.flush() {
            Ok(()) => {
                connection.stalled = None;
                if connection.pending_sent { s.sent.fetch_add(1, Ordering::Relaxed); connection.pending_sent = false; }
            }
            Err(error) => match io_error(error) {
                ErrorCode::WouldBlock => {
                    if connection.stalled.get_or_insert_with(Instant::now).elapsed() >= TIMEOUT { return Err(ErrorCode::Timeout); }
                    return Ok(());
                }
                e => return Err(e),
            },
        }
        // One send per pass bounds TLS CPU and allocations. Application messages
        // are never replayed on a new connection generation.
        if let Some(message) = s.send.pop() {
            let bytes = body(shared, owner, message.range);
            let _ = shared.buffers.release(owner, message.range.buffer, true);
            let bytes = bytes?;
            let message = if message.kind == MESSAGE_TEXT { Message::Text(String::from_utf8(bytes).map_err(|_| ErrorCode::InvalidArgument)?.into()) }
                else { Message::Binary(bytes.into()) };
            match connection.ws.send(message) {
                Ok(()) => { s.sent.fetch_add(1, Ordering::Relaxed); }
                // Tungstenite retains the accepted frame on WouldBlock. Flush it
                // on the next pass; retrying send would duplicate the message.
                Err(error) => match io_error(error) {
                    ErrorCode::WouldBlock => { connection.stalled = Some(Instant::now()); connection.pending_sent = true; }
                    e => return Err(e),
                },
            }
        }
        Ok(())
    }
    pub(super) fn run(shared: Arc<Shared>, partition: usize) {
        let mut connections: Vec<Option<Connection>> = (0..MAX_SOCKETS).map(|_| None).collect();
        while !shared.shutdown.load(Ordering::Acquire) {
            for i in (partition..MAX_SOCKETS).step_by(2) {
                let s = &shared.transport.sockets[i];
                let id = s.id.load(Ordering::Acquire);
                if id == 0 { continue; }
                let owner = s.owner.load(Ordering::Acquire);
                if !shared.owner_alive(owner) || s.closing.load(Ordering::Acquire) {
                    if let Some(mut c) = connections[i].take() { let _ = c.ws.close(None); }
                    for _ in 0..SOCKET_QUEUE {
                        if let Some(m) = s.send.pop() { let _ = shared.buffers.release(owner, m.range.buffer, true); }
                        if let Some(m) = s.receive.pop() { let _ = shared.buffers.release(owner, m.range.buffer, true); }
                    }
                    s.state.store(STOPPED, Ordering::Release);
                    if !shared.owner_alive(owner) || s.released.load(Ordering::Acquire) { s.id.store(0, Ordering::Release); }
                    continue;
                }
                if s.state.load(Ordering::Acquire) == ACCEPTED {
                    let url = s.url.try_get().map(|u| *u);
                    if let Some(url) = url {
                        let result = policy(&shared, owner).and_then(|policy| connect(url.as_str(), &policy));
                        match result {
                            Ok(ws) if shared.owner_alive(owner) && !s.closing.load(Ordering::Acquire) => {
                                connections[i] = Some(Connection { id, ws, pending: None, stalled: None, pending_sent: false });
                                s.state.store(RUNNING, Ordering::Release);
                            }
                            Ok(_) => {},
                            Err(error) => { s.error.store(error.as_u32(), Ordering::Relaxed); s.state.store(FAILED, Ordering::Release); }
                        }
                        shared.notify(owner);
                    }
                }
                if let Some(c) = &mut connections[i] {
                    if c.id != id { connections[i] = None; continue; }
                    if let Err(error) = pump(&shared, s, c) {
                        for _ in 0..SOCKET_QUEUE {
                            if let Some(m) = s.send.pop() { let _ = shared.buffers.release(owner, m.range.buffer, true); }
                        }
                        s.error.store(error.as_u32(), Ordering::Relaxed);
                        s.state.store(if error == ErrorCode::Cancelled { FINISHED } else { FAILED }, Ordering::Release);
                        connections[i] = None;
                        shared.notify(owner);
                    }
                }
            }
            for i in (partition..MAX_HTTP_REQUESTS).step_by(2) { http_step(&shared, i); }
            std::thread::park_timeout(Duration::from_millis(5));
        }
    }
}
