//! Pointer-free, little-endian PCM and retained binary data. All handles belong
//! to one behavior attachment; stop/travel/detach invalidate them. An audio frame
//! is one sample per channel, **not** a rendered frame. Existing ABI-3 layouts are
//! unchanged. Unknown flags, representations and reserved fields are rejected.

use bytemuck::{Pod, Zeroable};

pub const MEDIA_VERSION: u32 = 1;
pub const MAX_DEVICES: usize = 32;
pub const MAX_OWNERS: usize = 16;
pub const MAX_INPUTS: usize = 4;
pub const MAX_OUTPUTS: usize = 8;
pub const MAX_STREAMS: usize = MAX_INPUTS + MAX_OUTPUTS;
pub const MAX_OWNER_STREAMS: usize = 3;
pub const MAX_BUFFERS: usize = 32;
pub const MAX_OWNER_BUFFERS: usize = 8;
pub const MAX_BUFFER_BYTES: usize = 256 * 1024;
pub const MAX_COPY_BYTES: usize = 4096;
pub const MAX_FRAME_BYTES: usize = 8192;
pub const MAX_FRAME_OPS: usize = 64;
pub const MAX_OWNER_FRAME_OPS: usize = 16;
pub const MAX_SOCKETS: usize = 4;
pub const MAX_HTTP_REQUESTS: usize = 4;
pub const MAX_MESSAGE_BYTES: usize = MAX_BUFFER_BYTES;
pub const STREAM_BLOCKS: usize = 8;
pub const PCM_BLOCK_BYTES: usize = 8192;
pub const MAX_CONTROL_MESSAGES: usize = 16;
pub const MAX_URL_BYTES: usize = 1024;

pub const INPUT: u32 = 1;
pub const OUTPUT: u32 = 2;
pub const PCM_F32: u32 = 1;
pub const PCM_I16: u32 = 2;
pub const LAYOUT_MONO: u32 = 1;
pub const LAYOUT_STEREO: u32 = 2;

pub const DEVICE_AVAILABLE: u32 = 1;
pub const DEVICE_DEFAULT: u32 = 2;
pub const DEVICE_SELECTABLE: u32 = 4;
pub const DEVICE_SYSTEM_ROUTED: u32 = 8;

pub const PERMISSION_UNKNOWN: u32 = 0;
pub const PERMISSION_NOT_DETERMINED: u32 = 1;
pub const PERMISSION_GRANTED: u32 = 2;
pub const PERMISSION_DENIED: u32 = 3;
pub const PERMISSION_RESTRICTED: u32 = 4;
pub const PERMISSION_SYSTEM_CONTROLLED: u32 = 5;

pub const ACCEPTED: u32 = 1;
pub const RUNNING: u32 = 2;
pub const DRAINING: u32 = 3;
pub const FINISHED: u32 = 4;
pub const STOPPED: u32 = 5;
pub const FAILED: u32 = 6;
pub const STREAM_INTERRUPTED: u32 = 7;

pub const CONTROL_STOP: u32 = 1;
pub const CONTROL_FLUSH: u32 = 2;
pub const CONTROL_MUTE: u32 = 3;
pub const CONTROL_GAIN: u32 = 4;
pub const CONTROL_FINISH: u32 = 5;
pub const CONTROL_CLOSE: u32 = 6;

pub const MESSAGE_TEXT: u32 = 1;
pub const MESSAGE_BINARY: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u32,
    pub representation: u32,
    pub layout: u32,
}

impl AudioFormat {
    pub const MONO_48K: Self = Self { sample_rate: 48_000, channels: 1,
        representation: PCM_F32, layout: LAYOUT_MONO };
    pub const STEREO_48K: Self = Self { channels: 2, layout: LAYOUT_STEREO, ..Self::MONO_48K };
    #[must_use]
    pub const fn frame_bytes(self) -> usize {
        self.channels as usize * if self.representation == PCM_I16 { 2 } else { 4 }
    }
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.sample_rate >= 8_000 && self.sample_rate <= 96_000
            && ((self.channels == 1 && self.layout == LAYOUT_MONO)
                || (self.channels == 2 && self.layout == LAYOUT_STEREO))
            && (self.representation == PCM_F32 || self.representation == PCM_I16)
    }
}

/// IDs are valid only in this process's device-snapshot generation. `0` always
/// requests the current default. A label is bounded UTF-8 (not NUL terminated).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct AudioDeviceInfo {
    pub id: u64,
    pub direction: u32,
    pub flags: u32,
    pub label_len: u32,
    pub reserved: u32,
    pub label: [u8; 96],
}
impl Default for AudioDeviceInfo { fn default() -> Self { Self::zeroed() } }

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct AudioDevicesStatus {
    pub revision: u64,
    pub count: u32,
    pub permission: u32,
    pub error: u32,
    pub voice_processing_supported: u32,
}

/// Zero voice-processing flags request raw audio. Unsupported requests fail
/// explicitly; duplex does not imply echo cancellation. Queues drop newest input
/// and reject whole output writes. `queue_frames == 0` chooses 80 ms.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct AudioStreamConfig {
    pub device: u64,
    pub format: AudioFormat,
    pub queue_frames: u32,
    pub voice_processing: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct AudioStreamStatus {
    pub state: u32,
    pub error: u32,
    pub format: AudioFormat,
    pub device_format: AudioFormat,
    pub queued_frames: u32,
    pub writable_frames: u32,
    pub dropped_frames: u64,
    pub underrun_frames: u64,
    pub timestamp_ns: u64,
    pub sequence: u64,
    pub effective_device: u64,
    pub discontinuities: u32,
    pub voice_processing_effective: u32,
    /// Estimated queued + device latency; u64::MAX when no native timing exists.
    pub latency_ns: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct BufferRange {
    pub buffer: u64,
    pub offset: u32,
    pub length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct BufferInfo {
    pub length: u32,
    pub sealed: u32,
}

/// Capture timestamp is the first frame's estimated capture time in nanoseconds
/// since the media service's monotonic epoch (`idtx_media_clock`). Gaps change
/// discontinuities and sequence; timestamps never depend on rendering.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct AudioBuffer {
    pub range: BufferRange,
    pub format: AudioFormat,
    pub timestamp_ns: u64,
    pub sequence: u64,
    pub frames: u32,
    pub discontinuities: u32,
}

/// Small, bounded bidirectional frame/isolated-worker message. Buffer ranges are
/// retained while queued; the receiver owns one reference and must release it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct ProcessingMessage {
    pub range: BufferRange,
    pub kind: u32,
    pub values: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct SocketStatus {
    pub state: u32,
    pub error: u32,
    pub send_capacity: u32,
    pub received_messages: u32,
    pub sent_messages: u64,
    pub close_code: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct SocketMessage {
    pub range: BufferRange,
    pub kind: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct BufferedHttpResult {
    pub body: BufferRange,
    pub state: u32,
    pub error: u32,
    pub status: u32,
    pub reserved: u32,
}

const _: () = {
    assert!(core::mem::size_of::<AudioFormat>() == 16);
    assert!(core::mem::size_of::<AudioDeviceInfo>() == 120);
    assert!(core::mem::size_of::<AudioDevicesStatus>() == 24);
    assert!(core::mem::size_of::<AudioStreamConfig>() == 32);
    assert!(core::mem::size_of::<AudioStreamStatus>() == 104);
    assert!(core::mem::size_of::<BufferRange>() == 16);
    assert!(core::mem::size_of::<BufferInfo>() == 8);
    assert!(core::mem::size_of::<AudioBuffer>() == 56);
    assert!(core::mem::size_of::<ProcessingMessage>() == 32);
    assert!(core::mem::size_of::<SocketStatus>() == 32);
    assert!(core::mem::size_of::<SocketMessage>() == 24);
    assert!(core::mem::size_of::<BufferedHttpResult>() == 32);
};
