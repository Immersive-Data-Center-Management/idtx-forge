//! Explicitly retained host-owned binary data. At most 4 KiB is copied by a
//! slice operation; frame callers additionally share the host's operation/byte
//! budget. Large assembly/processing belongs in `on_media`. Seal before handing
//! a range to playback, HTTP, WebSocket or another execution context.

use crate::{media_imports as ffi, result::Result};
pub use crate::abi::media::{BufferInfo, BufferRange};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ByteBuffer(pub u64);
impl ByteBuffer {
    pub fn create(length: usize) -> Result<Self> {
        let mut id = 0;
        ffi::check(unsafe { ffi::idtx_buffer_create(ffi::length(length)?, &mut id) })?;
        Ok(Self(id))
    }
    pub fn info(self) -> Result<BufferInfo> {
        let mut info = BufferInfo::default();
        ffi::check(unsafe { ffi::idtx_buffer_info(self.0, &mut info) })?; Ok(info)
    }
    pub fn range(self, offset: u32, length: u32) -> BufferRange { BufferRange { buffer: self.0, offset, length } }
    pub fn read(self, offset: u32, bytes: &mut [u8]) -> Result<()> {
        ffi::check(unsafe { ffi::idtx_buffer_read(self.0, offset, bytes.as_mut_ptr(), ffi::length(bytes.len())?) })
    }
    pub fn write(self, offset: u32, bytes: &[u8]) -> Result<()> {
        ffi::check(unsafe { ffi::idtx_buffer_write(self.0, offset, bytes.as_ptr(), ffi::length(bytes.len())?) })
    }
    pub fn seal(self) -> Result<()> { ffi::check(unsafe { ffi::idtx_buffer_seal(self.0) }) }
    /// A Rust Copy copies the identity only. Call retain for an additional owned
    /// reference and release each reference exactly once. Service queues retain
    /// their own references, so release after enqueue is safe.
    pub fn retain(self) -> Result<Self> { ffi::check(unsafe { ffi::idtx_buffer_retain(self.0) })?; Ok(self) }
    pub fn release(self) -> Result<()> { ffi::check(unsafe { ffi::idtx_buffer_release(self.0) }) }
}
