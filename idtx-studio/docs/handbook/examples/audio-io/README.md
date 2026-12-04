# Portable audio samples

Open this directory as a Conductor project, rebuild the SDK/native runtime, then
use **Preview in Runtime** or cook for Windows, macOS, Quest or visionOS.

* `project.toml`: two generated outputs (48 kHz f32 and 22.05 kHz i16). No
  microphone permission or network access. Buffers are generated once and reused.
* For local capture, copy `project-local.toml` to `project.toml`. Authorize the
  microphone; the cube displays a peak meter. PCM processing runs in `on_media`;
  the frame callback receives a scalar ten times per second. No network grant.
* For duplex, copy `project-duplex.toml` to `project.toml`. Run
  `cargo run -p idtx-media --features net --example relay`, then launch two
  clients. Both capture while playing the remote client and a quiet generated
  tone. On headsets, use the relay machine's LAN address in the context URL and
  both network allowlists. A WSS deployment uses the same client with a trusted
  certificate and `wss://` URL.

Microphone preview requires `input = true` and a `microphone_purpose` in the open
project's `[audio]` settings, in addition to native Runtime audio support. These
can be set in **Project → Settings → Audio**. Preview uses the open project's
settings; opening a different USD stage keeps those same project settings.

The relay's binary schema (mono 16 kHz f32 little-endian PCM) is **sample code**.
The Runtime does not interpret it. Text/binary fragmentation, retained HTTP
bodies, policy rejection and cancellation have independent integration fixtures
in `crates/idtx-media/tests/network.rs`.

Set context `enabled` to `false` for an audio-disabled baseline without changing
the cooked binary or rendering settings. For a controlled UI comparison, replay
the same meter/scene updates in every run. Stop/restart Preview to reopen after
permission or route interruption; these samples deliberately do not reconnect
or replay application messages automatically.

See [the contract and acceptance procedure](../../src/reference/audio.md). Cross-compilation
and fake-device tests do not establish hardware latency or rendering acceptance.
