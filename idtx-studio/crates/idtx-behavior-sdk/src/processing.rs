//! Off-frame project execution. `#[behavior] fn on_media(&mut self, &Ctx)` runs
//! on a bounded processing executor in a **different WASM store**. Its singleton
//! starts from Default, has no live scene/world access, and is never entered by
//! rendering. It runs at most once per 10 ms, with bounded fuel; missed periods
//! are skipped. Exchange small messages or sealed buffer ranges explicitly.

use crate::{media_imports as ffi, result::Result};
pub use crate::abi::media::ProcessingMessage;

pub struct Processing;
impl Processing {
    pub fn start() -> Result<()> { ffi::check(unsafe { ffi::idtx_processing_start(1) }) }
    pub fn stop() -> Result<()> { ffi::check(unsafe { ffi::idtx_processing_start(0) }) }
    pub fn state() -> Result<u32> {
        let mut out = 0; ffi::check(unsafe { ffi::idtx_processing_state(&mut out) })?; Ok(out)
    }
    /// Frame → worker or worker → frame. Receiving a range transfers one buffer
    /// reference; the receiver releases it. No named-event payloads are used.
    pub fn send(message: ProcessingMessage) -> Result<()> { ffi::check(unsafe { ffi::idtx_processing_send(&message) }) }
    pub fn receive() -> Result<ProcessingMessage> {
        let mut out = ProcessingMessage::default();
        ffi::check(unsafe { ffi::idtx_processing_receive(&mut out) })?; Ok(out)
    }
}
