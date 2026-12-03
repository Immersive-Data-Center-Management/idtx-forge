//! Bounded capability-gated guest memory bridge for multiplayer commands.
use crate::{multiplayer::MultiplayerOp, stage_access::HostState};
use idtx_behavior_abi::{ErrorCode, MAX_MULTIPLAYER_REQUEST_BYTES};
use wasmtime::{Caller, Linker};

fn admit(
    mut caller: Caller<'_, HostState>,
    ptr: u32,
    len: u32,
    ticket_ptr: u32,
    scene_only: bool,
) -> u32 {
    if len as usize > MAX_MULTIPLAYER_REQUEST_BYTES {
        return ErrorCode::InvalidArgument.as_u32();
    }
    let Some(memory) = super::memory(&mut caller) else {
        return ErrorCode::InvalidArgument.as_u32();
    };
    if (ticket_ptr as usize)
        .checked_add(8)
        .is_none_or(|end| end > memory.data_size(&caller))
    {
        return ErrorCode::InvalidArgument.as_u32();
    }
    let Some(json) = super::read_bytes(&mut caller, ptr, len) else {
        return ErrorCode::InvalidArgument.as_u32();
    };
    let Ok(op) = serde_json::from_slice::<MultiplayerOp>(&json) else {
        return ErrorCode::InvalidArgument.as_u32();
    };
    if op.is_scene_edit() != scene_only {
        return ErrorCode::CapabilityDenied.as_u32();
    }
    let capabilities = caller.data().capabilities;
    match caller.data_mut().multiplayer.post(op, capabilities) {
        Ok(ticket) => {
            // Output range was validated before admission; no mutation can
            // change guest memory size between this check and this write.
            if memory
                .write(&mut caller, ticket_ptr as usize, &ticket.to_le_bytes())
                .is_err()
            {
                return ErrorCode::InvalidArgument.as_u32();
            }
            ErrorCode::Ok.as_u32()
        }
        Err(error) => error.as_u32(),
    }
}

pub(super) fn link(
    linker: &mut Linker<HostState>,
    caps: crate::Capabilities,
) -> Result<(), wasmtime::Error> {
    if caps.multiplayer {
        linker.func_wrap(
            "idtx",
            "idtx_multiplayer_request",
            |caller: Caller<'_, HostState>, ptr: u32, len: u32, ticket: u32| {
                admit(caller, ptr, len, ticket, false)
            },
        )?;
    }
    linker.func_wrap(
        "idtx",
        "idtx_scene_edit_request",
        |caller: Caller<'_, HostState>, ptr: u32, len: u32, ticket: u32| {
            admit(caller, ptr, len, ticket, true)
        },
    )?;

    linker.func_wrap(
        "idtx",
        "idtx_multiplayer_poll",
        |mut caller: Caller<'_, HostState>,
         ticket: u64,
         ptr: u32,
         cap: u32,
         metadata_ptr: u32|
         -> u32 {
            if !caller.data().capabilities.multiplayer && !caller.data().capabilities.stage_edit {
                return ErrorCode::CapabilityDenied.as_u32();
            }
            let Some(memory) = super::memory(&mut caller) else {
                return ErrorCode::InvalidArgument.as_u32();
            };
            let Some((metadata, body)) = caller.data().multiplayer.result(ticket) else {
                return ErrorCode::NotFound.as_u32();
            };
            let size = memory.data_size(&caller);
            let body_end = (ptr as usize).checked_add(body.len());
            let metadata_end =
                (metadata_ptr as usize).checked_add(std::mem::size_of_val(&metadata));
            if body.len() > cap as usize
                || body_end.is_none_or(|end| end > size)
                || metadata_end.is_none_or(|end| end > size)
            {
                return ErrorCode::InvalidArgument.as_u32();
            }
            // Disallow overlapping result buffers so a successful poll cannot
            // corrupt its body with the metadata write. Pending polls have no body.
            if !body.is_empty()
                && (ptr as usize) < metadata_end.unwrap()
                && (metadata_ptr as usize) < body_end.unwrap()
            {
                return ErrorCode::InvalidArgument.as_u32();
            }
            let body = body.to_vec();
            if memory.write(&mut caller, ptr as usize, &body).is_err()
                || memory
                    .write(
                        &mut caller,
                        metadata_ptr as usize,
                        bytemuck::bytes_of(&metadata),
                    )
                    .is_err()
            {
                return ErrorCode::InvalidArgument.as_u32();
            }
            caller.data_mut().multiplayer.consume(ticket);
            ErrorCode::Ok.as_u32()
        },
    )?;
    Ok(())
}
