//! Allocations and destruction on a handoff thread violate the render contract.
use idtx_media::{abi::*, Limits, MediaService};
use std::{alloc::{GlobalAlloc, Layout, System}, cell::Cell, sync::atomic::{AtomicUsize, Ordering}};

thread_local! { static TRACK: Cell<bool> = const { Cell::new(false) }; }
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static DEALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
struct Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACK.try_with(Cell::get).unwrap_or(false) { ALLOCATIONS.fetch_add(1, Ordering::Relaxed); }
        // SAFETY: delegate the allocator contract unchanged.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if TRACK.try_with(Cell::get).unwrap_or(false) { DEALLOCATIONS.fetch_add(1, Ordering::Relaxed); }
        // SAFETY: pointer and layout came from this allocator's System allocation.
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn control_transfer_and_retirement_allocate_and_destroy_no_storage() {
    let service = MediaService::deterministic();
    let client = service.register(Default::default(), Limits::default()).unwrap();
    let mut bytes = [0u8; 1024];
    TRACK.set(true);
    let id = client.buffer_create(bytes.len()).unwrap();
    client.buffer_write(id, 0, &bytes).unwrap();
    client.buffer_read(BufferRange { buffer: id, offset: 0, length: 1024 }, &mut bytes).unwrap();
    client.buffer_seal(id).unwrap();
    client.processing_send(ProcessingMessage { range: BufferRange { buffer: id, offset: 0, length: 1024 }, ..Default::default() }).unwrap();
    let transferred = client.worker().processing_receive().unwrap();
    client.buffer_release(transferred.range.buffer).unwrap();
    client.buffer_release(id).unwrap();
    let output = client.audio_open(OUTPUT, AudioStreamConfig { format: AudioFormat::MONO_48K, ..Default::default() }).unwrap();
    client.audio_control(output, CONTROL_STOP, 0.0).unwrap();
    client.audio_control(output, CONTROL_CLOSE, 0.0).unwrap();
    client.retire();
    TRACK.set(false);
    assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), 0);
    assert_eq!(DEALLOCATIONS.load(Ordering::Relaxed), 0);
}
