# Barflarf agent guide

[README.md](README.md) is the user-facing build and usage guide. [SPEC.md](SPEC.md) defines feature behavior and storage formats. This file records where to work, what to preserve, and how to verify changes. Keep the player lightweight: native Slint UI, no WebView, and no new dependency without a concrete need.

## Project map

| Path | Responsibility |
| --- | --- |
| [`ui/player.slint`](ui/player.slint) | Window layout, colors, `Metrics` sizing constants, keyboard bindings, and playlist/waveform rendering. `ui/icons/` and `ui/fonts/` are bundled by [`build.rs`](build.rs). |
| [`src/desktop.rs`](src/desktop.rs) | Linux entry point, XDG directories and playlist file, Slint bindings, playlist and transport state, analysis worker, and live config reload. |
| [`src/audio.rs`](src/audio.rs) | Shared Rodio output, sink lifecycle, and decoder setup. |
| [`src/storage.rs`](src/storage.rs) | Shared TOML parsing, file identity stamps, analysis cache validation, and atomic writes. Platform directory resolution and playlist formats live in `desktop.rs` and `android.rs`. |
| [`src/android.rs`](src/android.rs), [`src/android/`](src/android/) | Phone UI and picker bindings, JNI media bridge, and service-owned Android playback and playlist. [`android/`](android/) contains the Java activity, media browser service, and APK packaging. |
| [`src/analysis.rs`](src/analysis.rs) | Stream-based Symphonia decoding, RMS buckets, BS.1770 metrics via `ebur128`, and gain calculation. Keep this independent of Slint, file picking, and platform-specific paths. |
| [`src/ui.rs`](src/ui.rs) | Generated Slint types and display helpers shared by both platforms: waveform resampling, time labels, progress, and color overrides. |
| [`src/lib.rs`](src/lib.rs) | Module wiring and the Android entry point. [`src/main.rs`](src/main.rs) starts the Linux player. |
| [`tests/analysis.rs`](tests/analysis.rs) | Waveform format and normalization tests. Desktop modules also contain unit tests and the FFmpeg-backed codec/seek test. |

## Invariants to preserve

- Never rewrite source audio or metadata. Playback and background analysis must support the same formats: MP3, FLAC, PCM WAV, Ogg Vorbis, and AAC in M4A. Keep decoding for analysis off the UI thread; a cache miss delays playback without blocking the UI.
- Keep analysis version, source identity, and waveform encoding distinct. The `v3:` payload stores 4,096 equal-duration RMS levels as padded Base64; the exact encoding is in the spec. Bump the relevant cache or payload version when incompatible analysis changes land. The RMS display averages energy when merging buckets and does not interpolate when reusing them. Keep bar width and gap fixed in physical pixels as the available width changes.
- Measure integrated loudness and true peak independently of the configured target. Apply gain once at track start, defaulting to −14 LUFS and limited by a −1 dBTP ceiling. With no valid measurements, do not start playback. Neither analysis completion nor a live target change should alter gain mid-track.
- Keep selection separate from the current track. Adding tracks never starts playback. Space starts a different selected track or toggles pause on the current one. Held seek keys temporarily pause output without changing playback intent. A double-click on Previous must not audibly restart the current track. Stopping resets elapsed time; paused or stopped playback has no periodic progress redraws.
- Resolve paths with `directories::ProjectDirs` and respect the XDG overrides on Linux. Keep `config.toml` in config, `playlist.m3u8` in persistent data, and analysis in cache. M3U is internal only; preserve order and duplicates and save automatically on edits. Initialize missing files without overwriting existing ones. Slint owns default colors; TOML overrides them, and missing or invalid values fall back to Slint.

## Platform boundaries

- **Linux** is the supported player. The pinned Slint development revision uses Winit 0.31 for native Wayland and X11 file drops; switch to a released Slint version once it includes this backend. The file picker uses the separate XDG FileChooser portal. Keep software rendering unless a task explicitly calls for changing it.
- **Android** uses a NativeActivity APK (API 26+) with the system document picker, retained URI permissions, and local Rodio/AAudio playback. Verify picker permissions, reopening after relaunch, and seeking on a real device when changing document access. `content://` references are URIs, not filesystem paths. Android Auto projects the persisted playlist through the same media session as phone playback; Android Automotive OS is not a target. Verify Android Auto discovery and transport with the Desktop Head Unit or a parked vehicle.
- **Windows** is not wired up or verified. The non-Linux executable entry point is a stub. A port needs a native window and picker setup, Windows-compatible file identity and playlist paths, and playback/drop/persistence verification on Windows.

## Build and validate

Use Rust 1.95 or newer and the checked-in `Cargo.lock`. Linux build prerequisites and Android SDK/NDK commands are in the README.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked -- --include-ignored  # Requires FFmpeg with libmp3lame and libvorbis.
cargo build --locked --release
```

- For desktop smoke tests, point `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, and `XDG_CACHE_HOME` at separate subdirectories under a temporary directory. Use generated audio and avoid modifying the user's live settings or playlist. Test the portal picker and desktop drag-and-drop separately; unit tests do not cover either.
- **Do not let Xvfb auto-select a display on this machine.** Never use `Xvfb -displayfd` or `xvfb-run -a`: smoke tests have twice left the live Hyprland XWayland `:0` without its `/tmp/.X11-unix/X0` socket path. Use an explicit high display number (e.g. `Xvfb :99 -screen 0 800x600x24 -nolisten tcp`) only after checking that it is not the session's `$DISPLAY` and has no X lock, socket path (including an underscore-suffixed socket), or listener. If in doubt, pick another number. Set `DISPLAY` only for test processes, and clean up only the test PIDs you started. Check the original desktop display with `xdpyinfo` before and after the test; never remove existing X11 sockets or locks to make a test display available.
- For playback or analysis changes, run the FFmpeg-backed test, including VBR MP3/Vorbis seeking. For interaction or layout changes, also verify the actual window (including a narrow width, when relevant). When updating [`docs/player.png`](docs/player.png), use synthetic tracks and crop to the app window.
- Keep `target/` and temporary fixtures out of version control. Update README build, storage, or config details or SPEC behavior/format details alongside relevant changes, and report which platform builds and runtime paths were actually verified.

## README style

[README.md](README.md) is deliberately short. When editing it:

- Do not explain how to use the player. The UI follows standard UX patterns; the key bindings table is the only usage documentation.
- Cover only what a user cannot infer: build requirements and commands, storage locations, config options, and test commands. Put behavior details and implementation notes in SPEC.md or this file.
- Be concise: no restating, no marketing, no step-by-step instructions for obvious actions, and no implementation background.
- Use ASCII only: straight single and double quotes, `-` rather than en/em dashes or minus signs, `x` rather than a multiplication sign, and the words Up, Down, Left, and Right (or `>` for menu paths) rather than arrow characters. Check with `grep -nP '[^\x00-\x7F]' README.md`.
