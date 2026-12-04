# Audio and background processing

Media version 1 adds portable PCM devices, retained binary buffers, asynchronous
HTTP/WS/WSS and isolated processing to ABI 3. Use a matching Conductor/SDK/Runtime
distribution with native `audio`/`media-v1` support. Physical Windows, macOS, Quest
and Vision Pro rendering/latency acceptance remains a release gate; a successful
behavior build alone does not establish hardware support.

Enable requested capabilities and microphone purpose text in **Project Settings →
Audio**, then grant `audio_input` and/or `audio_output` on each behavior. Local audio
requires no network access. The existing `playback` grant remains animation-only.
External transport requires `net` plus the project's network allowlist. Input
grants do not grant network access; output-only projects need no microphone grant.

## API map

| SDK module | Main operations |
| --- | --- |
| `audio` | `AudioDevices::status/get/refresh/request_microphone_permission`; `AudioInput::open/read/status/mute/flush/stop/close`; `AudioOutput::open/enqueue/status/gain/mute/finish/stop/close` |
| `buffer` | `ByteBuffer::create/info/read/write/seal/retain/release`, offset/length `BufferRange` |
| `processing` | `Processing::start/stop/state/send/receive`, bounded `ProcessingMessage` |
| `net` | `BufferedRequest::send/poll/cancel/release` with independently retained response bodies |
| `sockets` | `WebSocket::connect/status/send_text/send_binary/receive/close/release` |

PCM is interleaved mono/stereo f32 or signed 16-bit little-endian, with delivered
and native formats reported separately. An **audio frame** is one sample per
channel. Default device ID is `0`; other IDs are opaque and process-local. Device
discovery and permission results are asynchronous snapshots. Unsupported selection,
permission denial, busy/unavailable devices and unsupported processing/format are
explicit states/errors. Duplex does not imply echo cancellation.

Run codecs, JSON/base64, VAD and sustained PCM processing in a behavior's
`on_media(&mut self, ctx: &Ctx)` method. It runs in a **separate WASM instance** on
a bounded worker, starting from `Default` with the same immutable context. It has
no live scene or renderer. Start it from `on_start`; exchange small messages or
sealed buffer ranges with frame code. `on_audio` is a small, coalesced control
notification, not a PCM callback. Use ordinary scene APIs and their completion
tickets for any project-decided scene changes.

Storage is bounded: 256 KiB per buffer, 8 buffers per owner, 32 total; 3 logical
streams per owner, 4 inputs/8 outputs total; at most 80 ms of queued PCM. Capture
drops newest on overflow; output accepts a whole range or returns `WouldBlock`.
Slice copies are at most 4 KiB/call and owner/frame, 8 KiB/frame in aggregate.
Processing has 4 MiB guest memory and small fuel/time allowances. Retry
`WouldBlock` on a later turn; never spin. Explicit release is required; copying a
Rust handle does not retain it. Host queues retain their own references.

Stop discards uncommitted data; finish drains committed playback. Already committed
device periods (up to 30 ms) and native hardware buffering can remain audible after
stop/gain/mute. Travel, detach and Preview stop invalidate ownership immediately;
workers perform disposal. Interruptions require explicit new opens. Old handles
and old network messages are never replayed on reconnect/resume.

For collision-dependent interactions, `ctx.physics().collider_status(entity)`
reports pending/ready/failed and a surface tolerance. It requires a native
`collider-fidelity-v1` Runtime; non-uniform primitive physics uses faithful convex
surfaces and explicitly diagnoses degenerate, reflected or sheared transforms.

## Runnable examples

Copy the [audio-io project](../../examples/audio-io/README.md) for local capture,
two generated outputs at different rates, and two-client duplex exchange through
a controlled relay. These are provider-neutral compositions: wire schemas,
activation policy, codecs and service interpretation remain project code.

Use identical scene/actions/UI, graphics settings and refresh rate for repeated
disabled, idle and active runs. Collect whole-frame CPU/GPU and presentation/XR
evidence for at least ten minutes and thermal steady state, including overflow,
stalled peers, permission/route changes and lifecycle teardown. The p99 handoff
ceiling is `min(100 µs, 1% of the display period)`; cooperative fuel/epoch guards
alone cannot enforce that native-time target. Missing counters require platform
tracing and must not be treated as zero.
