# Barflarf

![Barflarf playing a demo track, with an elapsed-time clock, a seekable waveform, and right-aligned playlist durations](docs/player.png)

Barflarf is a small Linux audio player built with Rust, Slint, Rodio, and Symphonia. It plays MP3, FLAC, PCM WAV, Ogg Vorbis, and AAC in M4A. The seekable waveform uses a 4,096-bucket RMS envelope to show detail in heavily compressed tracks. Bars keep their width and spacing as the window resizes. The UI bundles [JetBrains Mono](ui/fonts/OFL.txt).

## Run on Linux

Install Rust 1.95 or newer, a C toolchain, `pkg-config`, and ALSA development files (`alsa-lib` on Arch, `libasound2-dev` on Debian). The file picker uses the desktop's XDG FileChooser portal. On Wayland, Barflarf currently runs under XWayland because winit 0.30 only delivers file-drop events on X11 on Linux.

```sh
cargo run --release --locked
```

Click **+** or drop files onto the playlist. Adding tracks never starts playback. The centered clock shows elapsed time and resets to `00:00` when stopped. Playlist durations appear on the right once analysis finishes.

Click the waveform to seek. **Previous** restarts the current track if it has progressed; double-click it to play the previous track directly. Playback pauses while Barflarf waits up to 450 ms for a second click.

| Key | Action |
| --- | --- |
| Space | Start the selected track, or pause/resume it if it’s the current track |
| ↑ / ↓ | Move one row and keep only that row selected |
| Shift+↑ / Shift+↓ | Extend or shrink the selection by one row |
| Escape | Keep only the active row selected |
| ← / → | Seek to a 2-second mark, skipping any mark less than 1 second away; hold to seek silently |
| Enter | Play the selected track |
| Ctrl+↑ / Ctrl+↓ | Move the selected tracks together by one row |
| Delete | Remove the selected tracks |

## Install on Arch Linux or Omarchy

With Arch's `base-devel` installed, build and install from the checkout as a normal user:

```sh
cd pkgbuild
makepkg -si
```

The package installs the binary, desktop entry, and icon. On Omarchy, press **Super+Space** and search for **Barflarf**. If you previously created a per-user `barflarf.desktop`, remove it to let the packaged entry take precedence. On Wayland, install `xorg-xwayland` if it isn't already present. The file picker also requires `xdg-desktop-portal` and a backend that provides `FileChooser`.

This recipe builds the local checkout; it does not fetch a Barflarf release or publish to the AUR. Build without installing with `makepkg -s`, or uninstall with `sudo pacman -R barflarf`.

## Storage

| File | Default Linux location |
| --- | --- |
| Playlist | `~/.local/share/barflarf/playlist.m3u8` |
| Config | `~/.config/barflarf/config.toml` |
| Analysis cache | `~/.cache/barflarf/analysis/` |

The app respects `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, and `XDG_CACHE_HOME`. On launch, Barflarf creates a config template and an empty playlist if they’re missing. Tracks are saved automatically when added, removed, or reordered. Cache entries are disposable; deleting them does not affect the playlist, config, or audio files. The playlist format is for internal persistence, not import or export.

## Configuration

Barflarf reloads `config.toml` while running. This example overrides the colors and lowers the loudness target to −18 LUFS:

```toml
[colors]
background = "#202020"
text = "#909090"
accent = "#00AAD4"

[playback]
target_lufs = -18
```

- **Colors** take effect immediately. Missing or invalid values fall back to [`ui/player.slint`](ui/player.slint), where `Metrics` also defines waveform bar width, gap, radius, and inset.
- **Loudness** defaults to **−14 LUFS** and keeps a **−1 dBTP** true-peak ceiling. Target changes apply the next time a track starts without requiring reanalysis or changing gain mid-track. Uncached tracks wait for loudness analysis before starting, including on first play. If the track can’t be measured, Barflarf shows an error instead of playing it unnormalized.

## Verification

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test -- --include-ignored  # Requires FFmpeg with libmp3lame and libvorbis.
```

The media test generates all five supported formats, analyzes them, and checks forward and backward seeking, including VBR MP3 and Vorbis. On Hyprland 0.56.2, a drop from native Wayland Nautilus into XWayland Barflarf and a separate XDG portal picker selection both persisted. The desktop smoke test also covered PipeWire playback, auto-advance, pause, waveform seeking, reorder, removal, and live colors. With the software renderer, the release build at 580×460 with two cached tracks used 35.3 MiB RSS (20.7 MiB PSS); no CPU ticks were recorded over 15 idle seconds. These are measurements from one machine, excluding XWayland and portal processes.

## Android UI prototype

The shared Slint window links as an ARM64 Android NativeActivity library with sample playlist and waveform data. To reproduce, install an Android SDK platform and build-tools (tested with API 35), JDK, and NDK (tested with r28c), and set `ANDROID_HOME` and `ANDROID_NDK_HOME`:

```sh
rustup target add aarch64-linux-android
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android23-clang"
cargo build --locked --lib --target aarch64-linux-android
```

The prototype was cross-built, not run on a device. Android playback, picker, and persistence are not wired up. Before connecting them, prototype `ACTION_OPEN_DOCUMENT`, retain the URI's read permission when offered, and reopen the same `content://` URI after a relaunch. Check whether each provider's returned descriptor supports seeking; a URI must not be treated as a filesystem path. Use the same stream-based analysis core once a seekable input is available.
