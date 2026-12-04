//! Generic asynchronous WS/WSS (`net` grant + network policy). Message boundaries
//! survive fragmentation. The host handles TLS, ping/pong and close. There is no
//! automatic reconnect/replay. Text must be UTF-8; binary data is uninterpreted.
use crate::{media_imports as ffi, result::Result};
pub use crate::abi::media::{SocketMessage, SocketStatus};
use crate::abi::media::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebSocket(pub u64);
impl WebSocket {
    pub fn connect(url: &str) -> Result<Self> {
        let mut id = 0;
        ffi::check(unsafe { ffi::idtx_socket_connect(url.as_ptr(), ffi::length(url.len())?, &mut id) })?; Ok(Self(id))
    }
    pub fn status(self) -> Result<SocketStatus> {
        let mut out = SocketStatus::default(); ffi::check(unsafe { ffi::idtx_socket_status(self.0, &mut out) })?; Ok(out)
    }
    pub fn send_binary(self, range: BufferRange) -> Result<()> { self.send(range, MESSAGE_BINARY) }
    pub fn send_text(self, range: BufferRange) -> Result<()> { self.send(range, MESSAGE_TEXT) }
    fn send(self, range: BufferRange, kind: u32) -> Result<()> {
        ffi::check(unsafe { ffi::idtx_socket_send(self.0, &SocketMessage { range, kind, reserved: 0 }) })
    }
    /// Returned sealed range owns one ByteBuffer reference.
    pub fn receive(self) -> Result<SocketMessage> {
        let mut out = SocketMessage::default(); ffi::check(unsafe { ffi::idtx_socket_receive(self.0, &mut out) })?; Ok(out)
    }
    pub fn close(self) -> Result<()> { ffi::check(unsafe { ffi::idtx_socket_close(self.0, 0) }) }
    pub fn release(self) -> Result<()> { ffi::check(unsafe { ffi::idtx_socket_close(self.0, 1) }) }
}
