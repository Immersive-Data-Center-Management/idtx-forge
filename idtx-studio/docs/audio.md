# Audio, binary buffers and isolated processing (FR-010)

The additive ABI-3 media contract is version **1**. Use the matched Behavior SDK,
Conductor and native Runtime. `audio_input`, `audio_output` and `net` are independent
grants; `playback` continues to mean animation transport. There is no speech model,
activation phrase, service endpoint or scene-action dispatcher in the engine.

## Authoring and delivery

Project Settings → Audio writes the shared `[audio]` section of `project.toml`,
preview `run.toml` and cooked `run.toml`:

```toml
[audio]
input = true
output = true
microphone_purpose = "Capture microphone audio for this experience's level meter."
max_inputs = 4       # 0 selects the native ceiling
max_outputs = 8
owner_buffers = 8
minimum_media_version = 1
```

Grant each behavior only the capabilities it uses. Local capture needs
`audio_input`; generated playback needs `audio_output`; external exchange also
needs `net` and the ordinary `[network]` allowlist. Scene changes retain their
existing `stage_edit`/`multiplayer` authority. Verify capabilities and cooking
derive native feature requirements from additive imports. Packaging checks the
**selected binary's embedded metadata**, including `audio` and `media-v1`.

| Target | Implementation and packaging |
| --- | --- |
| Windows | CPAL WASAPI endpoints, enumeration/selection, `DeviceAccessInformation` privacy status; system-controlled settings do not promise an app permission dialog |
| macOS | CPAL Core Audio, AVFoundation asynchronous authorization; project usage text in Info.plist and microphone/JIT entitlements for signing; CLI/Conductor preview usage metadata |
| Quest native | CPAL AAudio plus Android AudioManager discovery; generated NativeActivity subclass, RECORD_AUDIO only for input projects, UI-thread permission request/results, audio focus and pause/resume; Java bridge included by both direct APK assembly and Gradle |
| visionOS | CPAL Core Audio RemoteIO and AVAudioSession play-and-record, asynchronous recording authorization, system-managed routing; generated Swift interruption/immersive-lifecycle bridge and project usage text |

Default routes are requested with device ID `0`. IDs are opaque, process-local
identities, not portable configuration strings. The published device snapshot is
bounded to 32 records; queries never enumerate hardware. Windows/macOS/Android
advertise selection where the backend exposes it. visionOS advertises
system-managed routing and rejects explicit selection. One physical input and one
physical output route are shared centrally; a conflicting simultaneous selection
returns `Busy`. Closing one logical stream does not close another owner's device.

## Public SDK

* `audio::{AudioDevices, AudioInput, AudioOutput}`: discover/request/open,
  timestamped capture buffers, incremental output, gain/mute, flush, stop, finish,
  status and explicit close.
* `buffer::ByteBuffer`: create, bounded offset read/write, seal, retain/release.
  Sealed data is immutable. A Rust `Copy` copies an identity, **not** a reference.
* `processing::Processing`: start/stop an isolated `on_media` worker, send/receive
  small `ProcessingMessage`s, optionally transferring sealed buffer ranges.
* `net::BufferedRequest`: retained request/response ranges with explicit ticket
  cancellation/release. The response body owns a separate reference after its
  first successful poll and survives ticket release.
* `sockets::WebSocket`: asynchronous WS/WSS connection state, text/binary sends,
  receive handles, queue capacity, close and release. The host assembles bounded
  fragments and handles ping/pong/close. Reconnection creates a new handle and
  never replays application messages.

The portable PCM formats are interleaved mono/stereo f32 little-endian and signed
16-bit little-endian, 8–96 kHz. An audio frame contains one sample per channel.
Input/output rates may differ. Mono is duplicated to stereo; stereo is averaged
to mono. Conversion uses streaming linear interpolation with phase retained
across chunks. Values are clipped to [-1, 1]; nonfinite samples become silence.
Device and delivered formats are reported separately. Voice-processing support
is currently zero; nonzero AEC/NS/AGC requests explicitly return `Unsupported`.

Capture batches are approximately 10 ms. Their first-sample timestamp is in
nanoseconds relative to `AudioDevices::clock_ns()`, derived from native capture
timing and a monotonic service epoch. Sequence and discontinuity counters expose
gaps. Playback reports the most recently published device scheduling timestamp
and estimated pending/device latency; `u64::MAX` means timing is unavailable.

`Accepted` means setup was queued. `Running` means the native route is ready.
`finish()` rejects new writes, drains source and committed device data, and
becomes `Finished` after the native playback timestamp. `stop()` discards
uncommitted data. Up to **30 ms of committed device-bound data** (two queued
periods plus a partially serviced period), plus native
hardware buffering, can remain audible; gain/mute changes have the same committed
period boundary so another stream's queued content is preserved. Mute/flush
discard the logical stream's uncommitted queue. Capture mute affects that consumer,
not another behavior sharing the microphone. There is no implicit local monitoring.

Capture reads transfer ownership when the queue item is consumed. A concurrent
stop/interruption can follow that transfer; already-owned buffers remain readable
until explicitly released or the behavior owner is retired.

Detach, level generation changes, Preview stop and host destruction retire the
owner immediately. Late results cannot target replacement owners. Workers close
devices and reclaim storage. Permission grants outlive handles. Interruptions
are terminal: resume permits explicit **new opens**, not reactivation of old
streams or replay of discarded audio. Terminal state remains queryable until
close/release. `WouldBlock` is a retryable ownership/queue/dispatch-budget result;
retry on a later turn rather than spin. Missing implementation, permission denial,
unavailable device, busy selection, unsupported format, stale handle, size limit,
cancellation, timeout and I/O failure have distinct results.

## Execution and ceilings

Native callbacks transfer preallocated bytes and timestamps. Mixing/conversion
runs on its own executor. Control/discovery/disposal and transport are workers.
`on_media` runs in a **different WASM store**, initialized from `Default` with the
binding's immutable context, no live world, renderer or graphics queue. Its frame
counterparts receive only small messages/handles. `on_audio` is a coalesced,
fuel-limited control notification, not a media-processing callback.

| Resource | Ceiling / policy |
| --- | --- |
| Media owners | 16 per process |
| Logical streams | 4 inputs + 8 outputs, at most 3 per owner |
| Stream queue | 8 batches, maximum 80 ms; capture drops newest, output rejects whole writes |
| Binary storage | 32 preallocated 256 KiB slots (8 MiB), at most 8 per owner |
| Frame slice copies | 4 KiB per call and owner, 8 KiB across the adapter frame |
| Ordinary frame operations | 16 per owner, 64 total |
| Reserved stop/mute/close/cancel operations | separate 16 per owner, 64 total; media saturation does not consume these credits |
| Frame notifications | at most 2 hooks / 16 visits, 2,000 fuel per hook, 4,000 total, within the existing behavior budget |
| Handoff target | p99 ≤ min(100 µs, 1% display period); fuel is not a submillisecond native-time guarantee |
| Executors | one control, one PCM mixer, two transport workers when networking is built, one isolated project worker |
| Project processing | at most one turn per 10 ms, 100,000 fuel per owner, 500,000 total / 2 ms cooperative batch; one startup per pass; 4 MiB guest memory |
| Transport | 4 sockets, 4 HTTP tickets; 256 KiB messages/responses; 4 queued sends and receives/socket |
| Socket work | 16 KiB read/write allowance per 5 ms pass; bounded TCP/TLS/handshake deadlines; no task/thread per packet |

Project limits can only lower these initial ceilings. Queues and ownership cells
make one attempt and return immediately on contention; there are no CAS retry
loops, waits or final-buffer destruction in imports. Sustained codecs, JSON,
base64, VAD and service adaptation belong in `on_media`. Native-only vendor
libraries still require their own host-extension/packaging integration; WS support
does not imply that every voice SDK runs in WASM.

WS maps to HTTP and WSS to HTTPS for `idtx-net-guard` and credential lookup,
preserving query parameters and explicit/effective ports. Like existing HTTP,
host reachability allows the named host's ports; credential origins separately
match scheme/host/port. Userinfo/fragments are rejected. Every resolved address
must pass policy; TCP connects only to the validated addresses. TLS verifies the
original hostname. Redirects are not followed, and Core collaboration grants
never authorize these connections.

## Samples and rendering acceptance

See [audio-io](handbook/examples/audio-io/README.md) for local capture, two generated
streams and two-client duplex exchange. Build all three with `cargo xtask
build-behavior <source.rs> --out <directory>`.

`metrics` builds publish fixed-size adapter-frame records to a worker-owned JSONL
sink. Set `IDTX_AUDIO_TRACE` to select a path; otherwise Runtime uses its existing
metrics output directory. Desktop/Quest scopes include behavior dispatch and draw;
visionOS uses the Swift compositor's whole-frame completion boundary. Records
include handoff time, operation/copy counts, drops, underruns, queue depth and lost
trace records. Formatting/file I/O stays on the worker. Missing GPU/reprojection/
thermal counters are `null`, not measured zeroes; combine the trace with existing
XR metrics and platform traces.

```sh
python3 tools/audio_acceptance.py baseline.jsonl active.jsonl \
  --display-hz 90 --uncertainty-ns 50000
```

Declare uncertainty from repeated baselines before testing. Keep binary, scene,
scripted UI/actions, resolution, quality, refresh and instrumentation fixed.
Compare disabled, enabled-idle, active capture + two outputs, maximum supported
load and overload. Collect at least ten minutes **after warmup**, continuing to
thermal steady state, including slow peers/consumers, route/permission changes,
travel and repeated suspend/resume. The tool reports p50/p95/p99/p99.9/max and CPU
deadline comparisons, and rejects lost records, inadequate duration and handoff
or CPU regressions. Also require native latency, GPU/presentation, dropped-frame
and XR reprojection evidence. A passing CPU report alone is not a release pass.

**Hardware release acceptance remains pending** for Windows preview/package,
signed macOS, physical Quest native and physical Vision Pro. Cross-compilation,
unit fixtures and maintained average FPS do not satisfy that gate. Record actual
latency/worker CPU and comparative traces per target before declaring audio ready.
