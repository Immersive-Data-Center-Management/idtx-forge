use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use idtx_behavior_abi::{ErrorCode, media::*};
use crate::handoff::Slot;

struct Buffer {
    id: u64,
    owner: u64,
    length: usize,
    references: u32,
    sealed: bool,
    data: Box<[u8]>,
}

struct Entry {
    buffer: Slot<Buffer>,
    id: AtomicU64,
    owner: AtomicU64,
    retained: AtomicU32,
}
pub(crate) struct Buffers { slots: Box<[Entry]> }
impl Buffers {
    pub fn new() -> Self {
        Self { slots: (0..MAX_BUFFERS).map(|_| Entry {
            buffer: Slot::new(Buffer { id: 0, owner: 0, length: 0, references: 0, sealed: false,
                data: vec![0; MAX_BUFFER_BYTES].into_boxed_slice() }),
            id: AtomicU64::new(0), owner: AtomicU64::new(0), retained: AtomicU32::new(0),
        }).collect() }
    }

    pub fn create(&self, owner: u64, length: usize, next: &AtomicU64) -> Result<u64, ErrorCode> {
        self.allocate(owner, length, next, None)
    }
    pub fn create_filled(&self, owner: u64, bytes: &[u8], next: &AtomicU64) -> Result<u64, ErrorCode> {
        self.allocate(owner, bytes.len(), next, Some(bytes))
    }
    fn allocate(&self, owner: u64, length: usize, next: &AtomicU64, contents: Option<&[u8]>) -> Result<u64, ErrorCode> {
        if length > MAX_BUFFER_BYTES { return Err(ErrorCode::SizeLimit); }
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(mut b) = slot.buffer.try_get() else { continue };
            if b.id != 0 { continue; }
            b.id = super::identity(next, index)?;
            b.owner = owner;
            b.length = length;
            b.references = u32::from(contents.is_none());
            b.sealed = contents.is_some();
            slot.retained.store(u32::from(contents.is_some()), Ordering::Relaxed);
            if let Some(bytes) = contents { b.data[..length].copy_from_slice(bytes); }
            slot.owner.store(owner, Ordering::Relaxed);
            slot.id.store(b.id, Ordering::Release);
            // Only the reclaimer publishes id=0, after wiping the old contents.
            return Ok(b.id);
        }
        Err(ErrorCode::WouldBlock)
    }

    fn get(&self, owner: u64, id: u64, host: bool) -> Result<crate::handoff::Guard<'_, Buffer>, ErrorCode> {
        let slot = self.slots.get(super::index(id)).ok_or(ErrorCode::StaleHandle)?;
        let b = slot.buffer.try_get().ok_or(ErrorCode::WouldBlock)?;
        if id == 0 || b.id != id || b.owner != owner || (b.references == 0 && (!host || slot.retained.load(Ordering::Acquire) == 0)) {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(b)
    }

    pub fn info(&self, owner: u64, id: u64) -> Result<BufferInfo, ErrorCode> {
        let b = self.get(owner, id, false)?;
        Ok(BufferInfo { length: b.length as u32, sealed: u32::from(b.sealed) })
    }
    pub fn read(&self, owner: u64, range: BufferRange, out: &mut [u8], host: bool) -> Result<(), ErrorCode> {
        let b = self.get(owner, range.buffer, host)?;
        let r = checked_range(range, b.length)?;
        if out.len() != r.len() { return Err(ErrorCode::InvalidArgument); }
        out.copy_from_slice(&b.data[r]);
        Ok(())
    }
    pub fn write(&self, owner: u64, id: u64, offset: usize, bytes: &[u8]) -> Result<(), ErrorCode> {
        let mut b = self.get(owner, id, false)?;
        if b.sealed || self.slots[super::index(id)].retained.load(Ordering::Acquire) != 0 { return Err(ErrorCode::ReadOnly); }
        let end = offset.checked_add(bytes.len()).filter(|&n| n <= b.length)
            .ok_or(ErrorCode::InvalidArgument)?;
        b.data[offset..end].copy_from_slice(bytes);
        Ok(())
    }
    pub fn seal(&self, owner: u64, id: u64) -> Result<(), ErrorCode> {
        self.get(owner, id, false)?.sealed = true;
        Ok(())
    }
    pub fn retain(&self, owner: u64, range: BufferRange, host: bool) -> Result<(), ErrorCode> {
        let mut b = self.get(owner, range.buffer, false)?;
        checked_range(range, b.length)?;
        if host && !b.sealed { return Err(ErrorCode::ReadOnly); }
        if host {
            let refs = &self.slots[super::index(range.buffer)].retained;
            if refs.fetch_add(1, Ordering::AcqRel) == u32::MAX {
                refs.fetch_sub(1, Ordering::Relaxed);
                return Err(ErrorCode::SizeLimit);
            }
        } else { b.references = b.references.checked_add(1).ok_or(ErrorCode::SizeLimit)?; }
        Ok(())
    }
    pub fn release(&self, owner: u64, id: u64, host: bool) -> Result<(), ErrorCode> {
        if host {
            let slot = self.slots.get(super::index(id)).ok_or(ErrorCode::StaleHandle)?;
            if id == 0 || slot.id.load(Ordering::Acquire) != id || slot.owner.load(Ordering::Acquire) != owner {
                return Err(ErrorCode::StaleHandle);
            }
            // Every internal queue/cursor owns exactly one credit. Reclamation
            // never reuses a slot while such a credit exists, even after retire.
            // Thus disposal needs no ownership-cell acquisition or retry queue.
            if slot.retained.load(Ordering::Acquire) == 0 { return Err(ErrorCode::StaleHandle); }
            slot.retained.fetch_sub(1, Ordering::Release);
            return Ok(());
        }
        let mut b = self.get(owner, id, host)?;
        let refs = &mut b.references;
        if *refs == 0 { return Err(ErrorCode::StaleHandle); }
        *refs -= 1;
        // Storage is always reclaimed and wiped by the control worker.
        Ok(())
    }
    pub fn receive(&self, owner: u64, id: u64) -> Result<(), ErrorCode> {
        let mut b = self.get(owner, id, true)?;
        let retained = &self.slots[super::index(id)].retained;
        if retained.load(Ordering::Acquire) == 0 { return Err(ErrorCode::StaleHandle); }
        b.references = b.references.checked_add(1).ok_or(ErrorCode::SizeLimit)?;
        retained.fetch_sub(1, Ordering::Release);
        Ok(())
    }

    /// Worker-only. Invalid owners cannot keep buffers alive through a hung peer.
    pub fn reclaim(&self, shared: &super::Shared) {
        for slot in &self.slots {
            let Some(mut b) = slot.buffer.try_get() else { continue };
            if b.id != 0 && slot.retained.load(Ordering::Acquire) == 0 && (!shared.owner_alive(b.owner) || b.references == 0) {
                let length = b.length;
                b.data[..length].fill(0);
                if let Some(owner) = shared.owner_slot(b.owner) {
                    owner.buffers.fetch_sub(1, Ordering::Relaxed);
                }
                b.id = 0;
                b.owner = 0;
                slot.id.store(0, Ordering::Release);
            }
        }
    }
}

fn checked_range(range: BufferRange, length: usize) -> Result<std::ops::Range<usize>, ErrorCode> {
    let start = range.offset as usize;
    let end = start.checked_add(range.length as usize).filter(|&end| end <= length)
        .ok_or(ErrorCode::InvalidArgument)?;
    Ok(start..end)
}
