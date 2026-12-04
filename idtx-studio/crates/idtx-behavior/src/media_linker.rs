//! No allocating marshalling helpers or deferred-work mutex accounting on the
//! media seam. Charge BEFORE touching guest bytes, validate destinations before
//! consuming a handle/message, and perform a single ownership attempt.
use super::{memory, range_valid, read_pod, write_checked};
use crate::{HostState, Capabilities};
use idtx_behavior_abi::{ErrorCode, media::*};
use wasmtime::{Caller, Linker};

type Result<T> = std::result::Result<T, ErrorCode>;
fn run(caller: &mut Caller<'_, HostState>, bytes: usize,
    f: impl FnOnce(&mut Caller<'_, HostState>, &idtx_media::Client) -> Result<()>) -> u32 {
    let Some(client) = caller.data().media.clone() else { return ErrorCode::Unsupported.as_u32() };
    let _guard = client.import_guard();
    let result = client.charge(bytes).and_then(|()| f(caller, &client));
    result.err().unwrap_or(ErrorCode::Ok).as_u32()
}
#[cfg(any(feature = "audio", feature = "net"))]
fn control(caller: &Caller<'_, HostState>, f: impl FnOnce(&idtx_media::Client) -> Result<()>) -> u32 {
    let Some(client) = &caller.data().media else { return ErrorCode::Unsupported.as_u32() };
    let _guard = client.import_guard();
    client.charge_control().and_then(|()| f(client)).err().unwrap_or(ErrorCode::Ok).as_u32()
}
fn output<T: bytemuck::Pod>(caller: &mut Caller<'_, HostState>, ptr: u32, f: impl FnOnce() -> Result<T>) -> Result<()> {
    if !range_valid(caller, ptr, std::mem::size_of::<T>()) { return Err(ErrorCode::InvalidArgument); }
    let value = f()?;
    if write_checked(caller, ptr, bytemuck::bytes_of(&value)) { Ok(()) } else { Err(ErrorCode::InvalidArgument) }
}
fn pod<T: bytemuck::Pod>(caller: &mut Caller<'_, HostState>, ptr: u32) -> Result<T> {
    read_pod(caller, ptr).ok_or(ErrorCode::InvalidArgument)
}

pub(super) fn link(linker: &mut Linker<HostState>, caps: Capabilities) -> wasmtime::Result<()> {
    linker.func_wrap("idtx", "idtx_buffer_create", |mut c: Caller<'_, HostState>, length: u32, out: u32| -> u32 {
        run(&mut c, 8, |c, m| output(c, out, || m.buffer_create(length as usize)))
    })?;
    linker.func_wrap("idtx", "idtx_buffer_info", |mut c: Caller<'_, HostState>, id: u64, out: u32| -> u32 {
        run(&mut c, 8, |c, m| output(c, out, || m.buffer_info(id)))
    })?;
    linker.func_wrap("idtx", "idtx_buffer_read", |mut c: Caller<'_, HostState>, id: u64, offset: u32, out: u32, length: u32| -> u32 {
        run(&mut c, length as usize, |c, m| {
            let memory = memory(c).ok_or(ErrorCode::InvalidArgument)?;
            let end = (out as usize).checked_add(length as usize).ok_or(ErrorCode::InvalidArgument)?;
            let bytes = memory.data_mut(c).get_mut(out as usize..end).ok_or(ErrorCode::InvalidArgument)?;
            m.buffer_read(BufferRange { buffer: id, offset, length }, bytes)
        })
    })?;
    linker.func_wrap("idtx", "idtx_buffer_write", |mut c: Caller<'_, HostState>, id: u64, offset: u32, ptr: u32, length: u32| -> u32 {
        run(&mut c, length as usize, |c, m| {
            let memory = memory(c).ok_or(ErrorCode::InvalidArgument)?;
            let end = (ptr as usize).checked_add(length as usize).ok_or(ErrorCode::InvalidArgument)?;
            let bytes = memory.data(c).get(ptr as usize..end).ok_or(ErrorCode::InvalidArgument)?;
            m.buffer_write(id, offset as usize, bytes)
        })
    })?;
    linker.func_wrap("idtx", "idtx_buffer_seal", |mut c: Caller<'_, HostState>, id: u64| -> u32 { run(&mut c, 0, |_, m| m.buffer_seal(id)) })?;
    linker.func_wrap("idtx", "idtx_buffer_retain", |mut c: Caller<'_, HostState>, id: u64| -> u32 {
        run(&mut c, 0, |_, m| m.buffer_retain(BufferRange { buffer: id, offset: 0, length: 0 }))
    })?;
    linker.func_wrap("idtx", "idtx_buffer_release", |mut c: Caller<'_, HostState>, id: u64| -> u32 { run(&mut c, 0, |_, m| m.buffer_release(id)) })?;
    linker.func_wrap("idtx", "idtx_media_clock", |mut c: Caller<'_, HostState>, out: u32| -> u32 {
        run(&mut c, 8, |c, m| output(c, out, || Ok(m.clock_ns())))
    })?;
    linker.func_wrap("idtx", "idtx_processing_start", |mut c: Caller<'_, HostState>, enabled: u32| -> u32 {
        run(&mut c, 0, |_, m| if enabled > 1 { Err(ErrorCode::InvalidArgument) } else { m.processing_start(enabled != 0) })
    })?;
    linker.func_wrap("idtx", "idtx_processing_state", |mut c: Caller<'_, HostState>, out: u32| -> u32 {
        run(&mut c, 4, |c, m| output(c, out, || m.processing_state()))
    })?;
    linker.func_wrap("idtx", "idtx_processing_send", |mut c: Caller<'_, HostState>, ptr: u32| -> u32 {
        run(&mut c, 32, |c, m| m.processing_send(pod(c, ptr)?))
    })?;
    linker.func_wrap("idtx", "idtx_processing_receive", |mut c: Caller<'_, HostState>, out: u32| -> u32 {
        run(&mut c, 32, |c, m| output(c, out, || m.processing_receive()))
    })?;

    #[cfg(feature = "audio")]
    if caps.audio_input || caps.audio_output {
        linker.func_wrap("idtx", "idtx_audio_devices", |mut c: Caller<'_, HostState>, out: u32| -> u32 {
            run(&mut c, 24, |c, m| output(c, out, || m.devices()))
        })?;
        linker.func_wrap("idtx", "idtx_audio_device", |mut c: Caller<'_, HostState>, index: u32, out: u32| -> u32 {
            run(&mut c, 120, |c, m| output(c, out, || m.device(index as usize)))
        })?;
        linker.func_wrap("idtx", "idtx_audio_refresh", |mut c: Caller<'_, HostState>| -> u32 { run(&mut c, 0, |_, m| m.refresh_devices()) })?;
        linker.func_wrap("idtx", "idtx_audio_status", |mut c: Caller<'_, HostState>, id: u64, out: u32| -> u32 {
            run(&mut c, 104, |c, m| output(c, out, || m.audio_status(id)))
        })?;
        linker.func_wrap("idtx", "idtx_audio_control", |mut c: Caller<'_, HostState>, id: u64, op: u32, value: f32| -> u32 {
            // Cancellation is a reserved control publication, available even
            // after the media copy/operation allowance has been consumed.
            if matches!(op, CONTROL_STOP | CONTROL_CLOSE | CONTROL_MUTE) {
                return control(&c, |m| m.audio_control(id, op, value));
            }
            run(&mut c, 0, |_, m| m.audio_control(id, op, value))
        })?;
    }
    #[cfg(feature = "audio")]
    if caps.audio_input {
        linker.func_wrap("idtx", "idtx_audio_permission_request", |mut c: Caller<'_, HostState>| -> u32 { run(&mut c, 0, |_, m| m.request_permission()) })?;
        linker.func_wrap("idtx", "idtx_audio_input_open", |mut c: Caller<'_, HostState>, ptr: u32, out: u32| -> u32 {
            run(&mut c, 40, |c, m| { let config = pod(c, ptr)?; output(c, out, || m.audio_open(INPUT, config)) })
        })?;
        linker.func_wrap("idtx", "idtx_audio_capture", |mut c: Caller<'_, HostState>, id: u64, out: u32| -> u32 {
            run(&mut c, 56, |c, m| output(c, out, || m.audio_capture(id)))
        })?;
    }
    #[cfg(feature = "audio")]
    if caps.audio_output {
        linker.func_wrap("idtx", "idtx_audio_output_open", |mut c: Caller<'_, HostState>, ptr: u32, out: u32| -> u32 {
            run(&mut c, 40, |c, m| { let config = pod(c, ptr)?; output(c, out, || m.audio_open(OUTPUT, config)) })
        })?;
        linker.func_wrap("idtx", "idtx_audio_enqueue", |mut c: Caller<'_, HostState>, id: u64, ptr: u32| -> u32 {
            run(&mut c, 16, |c, m| m.audio_enqueue(id, pod(c, ptr)?))
        })?;
    }

    #[cfg(feature = "net")]
    if caps.net { link_net(linker)?; }
    let _ = caps;
    Ok(())
}

#[cfg(feature = "net")]
fn link_net(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    linker.func_wrap("idtx", "idtx_socket_connect", |mut c: Caller<'_, HostState>, ptr: u32, length: u32, out: u32| -> u32 {
        run(&mut c, length as usize + 8, |c, m| {
            if length as usize > MAX_URL_BYTES { return Err(ErrorCode::SizeLimit); }
            let mut bytes = [0; MAX_URL_BYTES];
            memory(c).ok_or(ErrorCode::InvalidArgument)?.read(&*c, ptr as usize, &mut bytes[..length as usize]).map_err(|_| ErrorCode::InvalidArgument)?;
            let url = std::str::from_utf8(&bytes[..length as usize]).map_err(|_| ErrorCode::InvalidArgument)?;
            output(c, out, || m.socket_connect(url))
        })
    })?;
    linker.func_wrap("idtx", "idtx_socket_status", |mut c: Caller<'_, HostState>, id: u64, out: u32| -> u32 {
        run(&mut c, 32, |c, m| output(c, out, || m.socket_status(id)))
    })?;
    linker.func_wrap("idtx", "idtx_socket_send", |mut c: Caller<'_, HostState>, id: u64, ptr: u32| -> u32 {
        run(&mut c, 24, |c, m| m.socket_send(id, pod(c, ptr)?))
    })?;
    linker.func_wrap("idtx", "idtx_socket_receive", |mut c: Caller<'_, HostState>, id: u64, out: u32| -> u32 {
        run(&mut c, 24, |c, m| output(c, out, || m.socket_receive(id)))
    })?;
    linker.func_wrap("idtx", "idtx_socket_close", |c: Caller<'_, HostState>, id: u64, release: u32| -> u32 {
        control(&c, |m| m.socket_close(id, release != 0))
    })?;
    linker.func_wrap("idtx", "idtx_http_buffer_request", |mut c: Caller<'_, HostState>, method_ptr: u32, method_len: u32,
        url_ptr: u32, url_len: u32, type_ptr: u32, type_len: u32, body_ptr: u32, out: u32| -> u32 {
        let total = method_len as usize + url_len as usize + type_len as usize + 24;
        run(&mut c, total, |c, m| {
            if method_len > 16 || url_len as usize > MAX_URL_BYTES || type_len > 128 { return Err(ErrorCode::SizeLimit); }
            let mem = memory(c).ok_or(ErrorCode::InvalidArgument)?;
            let mut method = [0; 16]; let mut url = [0; MAX_URL_BYTES]; let mut content_type = [0; 128];
            for (ptr, bytes) in [(method_ptr, &mut method[..method_len as usize]), (url_ptr, &mut url[..url_len as usize]), (type_ptr, &mut content_type[..type_len as usize])] {
                mem.read(&*c, ptr as usize, bytes).map_err(|_| ErrorCode::InvalidArgument)?;
            }
            let text = |bytes| std::str::from_utf8(bytes).map_err(|_| ErrorCode::InvalidArgument);
            let request = idtx_media::HttpRequest::new(text(&method[..method_len as usize])?, text(&url[..url_len as usize])?,
                text(&content_type[..type_len as usize])?, pod(c, body_ptr)?)?;
            output(c, out, || m.http_request(request))
        })
    })?;
    linker.func_wrap("idtx", "idtx_http_buffer_result", |mut c: Caller<'_, HostState>, id: u64, out: u32| -> u32 {
        run(&mut c, 32, |c, m| output(c, out, || m.http_result(id)))
    })?;
    linker.func_wrap("idtx", "idtx_http_buffer_cancel", |c: Caller<'_, HostState>, id: u64, release: u32| -> u32 {
        control(&c, |m| m.http_cancel(id, release != 0))
    })?;
    Ok(())
}
