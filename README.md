# Barflarf

A lightweight Linux audio player written in Rust, with a seekable waveform and loudness normalization. Supports MP3, FLAC, PCM WAV, Ogg Vorbis, and AAC in M4A.

![Barflarf playing a demo track](docs/player.png)

## Controls

Click **+** or drop files onto the playlist to add tracks without starting playback. Click the waveform to seek.

| Key | Action |
| --- | --- |
| Space | Play the active row, or pause/resume if it’s the current track |
| Enter | Play the active row |
| Up / Down | Select the previous or next row |
| Shift+Up / Shift+Down | Extend or shrink the selection by one row |
| Escape | Keep only the active row selected |
| Left / Right | Seek to a 2-second mark, skipping marks less than 1 second away. Hold to seek silently |
| Ctrl+Up / Ctrl+Down | Move the selected tracks together by one row |
| Delete | Remove the selected tracks |

## Building

### Linux

Install Rust 1.95+, a C toolchain, `pkg-config`, and ALSA development files (`alsa-lib` on Arch, `libasound2-dev` on Debian).

```sh
cargo run --release --locked
```

Barflarf runs natively on Wayland or X11. A pinned Slint development revision provides Winit 0.31 beta and native Wayland drag-and-drop until a Slint release includes it. The system file picker requires `xdg-desktop-portal` and a FileChooser backend.

### Arch package

Install `base-devel`, then run from the checkout as a regular user:

```sh
cd pkgbuild
makepkg -si
```

Use `makepkg -s` to build without installing, or `sudo pacman -R barflarf` to uninstall.

### Android UI prototype

This builds an ARM64 NativeActivity library, not an APK. It shows demo data and has no playback, file picker, or persistence. It has not been tested on a device.

Install a JDK, Android SDK platform and build tools (tested with API 35), and NDK (tested with r28c). Set `ANDROID_HOME` and `ANDROID_NDK_HOME`, then run:

```sh
rustup target add aarch64-linux-android
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android23-clang"
cargo build --locked --lib --target aarch64-linux-android
```

## Storage

| File | Default Linux location |
| --- | --- |
| Playlist | `~/.local/share/barflarf/playlist.m3u8` |
| Config | `~/.config/barflarf/config.toml` |
| Analysis cache | `~/.cache/barflarf/analysis/` |

Barflarf respects `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, and `XDG_CACHE_HOME`. It creates missing config and playlist files on launch and saves playlist edits automatically. The playlist is for internal use only; the cache can be deleted safely.

## Configuration

Edit `config.toml` to override colors or set a loudness target:

```toml
[colors]
background = "#202020"
text = "#909090"
accent = "#00AAD4"

[playback]
target_lufs = -18
```

- **Colors** update immediately. Missing or invalid values use the defaults in [`ui/player.slint`](ui/player.slint).
- **Loudness** defaults to **−14 LUFS** with a **−1 dBTP** true-peak ceiling. Target changes apply at the next track start. Tracks without cached measurements wait for analysis; if it fails, they don’t play.

## Verification

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

To also test decoding, analysis, and seeking in all five formats, install FFmpeg with `libmp3lame` and `libvorbis`, then run `cargo test --locked -- --include-ignored`.

See [SPEC.md](SPEC.md) for behavior and storage formats.
