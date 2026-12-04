//! Additive imports have truthful native stubs: no hardware or transport success
//! is synthesized when an author compiles the SDK without a WASM host.
#![allow(dead_code)]
use crate::abi::media::*;

macro_rules! imports {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)+) => {
        #[cfg(target_arch = "wasm32")]
        #[link(wasm_import_module = "idtx")]
        unsafe extern "C" { $(pub fn $name($($arg: $ty),*) -> $ret;)+ }
        $(#[cfg(not(target_arch = "wasm32"))]
        pub unsafe fn $name($($arg: $ty),*) -> $ret {
            let _ = ($($arg),*);
            crate::abi::ErrorCode::Unsupported.as_u32() as $ret
        })+
    };
}
imports! {
    fn idtx_audio_devices(out: *mut AudioDevicesStatus) -> u32;
    fn idtx_audio_device(index: u32, out: *mut AudioDeviceInfo) -> u32;
    fn idtx_audio_refresh() -> u32;
    fn idtx_audio_permission_request() -> u32;
    fn idtx_audio_input_open(config: *const AudioStreamConfig, out: *mut u64) -> u32;
    fn idtx_audio_output_open(config: *const AudioStreamConfig, out: *mut u64) -> u32;
    fn idtx_audio_status(id: u64, out: *mut AudioStreamStatus) -> u32;
    fn idtx_audio_control(id: u64, operation: u32, value: f32) -> u32;
    fn idtx_audio_capture(id: u64, out: *mut AudioBuffer) -> u32;
    fn idtx_audio_enqueue(id: u64, range: *const BufferRange) -> u32;
    fn idtx_buffer_create(length: u32, out: *mut u64) -> u32;
    fn idtx_buffer_info(id: u64, out: *mut BufferInfo) -> u32;
    fn idtx_buffer_read(id: u64, offset: u32, out: *mut u8, length: u32) -> u32;
    fn idtx_buffer_write(id: u64, offset: u32, data: *const u8, length: u32) -> u32;
    fn idtx_buffer_seal(id: u64) -> u32;
    fn idtx_buffer_retain(id: u64) -> u32;
    fn idtx_buffer_release(id: u64) -> u32;
    fn idtx_processing_start(enabled: u32) -> u32;
    fn idtx_processing_state(out: *mut u32) -> u32;
    fn idtx_processing_send(message: *const ProcessingMessage) -> u32;
    fn idtx_processing_receive(out: *mut ProcessingMessage) -> u32;
    fn idtx_media_clock(out: *mut u64) -> u32;
    fn idtx_socket_connect(url: *const u8, length: u32, out: *mut u64) -> u32;
    fn idtx_socket_status(id: u64, out: *mut SocketStatus) -> u32;
    fn idtx_socket_send(id: u64, message: *const SocketMessage) -> u32;
    fn idtx_socket_receive(id: u64, out: *mut SocketMessage) -> u32;
    fn idtx_socket_close(id: u64, release: u32) -> u32;
    fn idtx_http_buffer_request(method: *const u8, method_len: u32, url: *const u8, url_len: u32, content_type: *const u8, content_type_len: u32, body: *const BufferRange, out: *mut u64) -> u32;
    fn idtx_http_buffer_result(id: u64, out: *mut BufferedHttpResult) -> u32;
    fn idtx_http_buffer_cancel(id: u64, release: u32) -> u32;
}

pub fn check(code: u32) -> crate::result::Result<()> { crate::result::check(crate::abi::ErrorCode::from_u32(code)) }
pub fn length(length: usize) -> crate::result::Result<u32> {
    u32::try_from(length).map_err(|_| crate::abi::ErrorCode::SizeLimit.into())
}
