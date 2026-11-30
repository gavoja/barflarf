# Barflarf

A lightweight audio player for Linux and Android written in Rust, with a seekable waveform and loudness normalization. Supports MP3, FLAC, PCM WAV, Ogg Vorbis, and AAC in M4A.

![Barflarf playing a demo track](docs/player.png)

## Controls

Click **+** or drop files onto the playlist to add tracks without starting playback. Click the waveform to seek. On launch, the waveform shows the first playlist track; flat placeholder bars appear while no waveform is loaded.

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

### Android player

Barflarf runs on Android 8 (API 26) or newer. Tap **+** to pick one or more audio files, then tap a playlist row to play it. Tapping the current row resumes playback if paused and does not restart it. Picking files never starts playback. Swipe a playlist row to the right to remove it without deleting the audio file. Long-press a row, then drag it to move it; release inside the playlist to drop it, or outside to cancel. Tap the waveform to seek. On first play, Barflarf shows analysis progress and waits for loudness and waveform measurements. Stop or Pause cancels a pending start. Later plays reuse valid cached measurements.

The Android interface defaults to 1.5× on top of the device’s display-density scale. To change it, edit `Metrics.android-ui-scale` in [`ui/player.slint`](ui/player.slint) and rebuild the APK. Waveform bar and gap sizes follow that scale and are rounded to whole physical pixels. Linux waveform bars and gaps remain three physical pixels wide.

The picker needs a provider that exposes a seekable document. Tracks with retained read access are restored after relaunch; a track without a persistent grant is available for the current session only.

To build a debug APK, install a JDK and the Rust target (`rustup target add aarch64-linux-android`). Place Google's [Android command-line tools](https://developer.android.com/studio#command-line-tools-only) under `~/.local/share/android-sdk/cmdline-tools/latest` (or set `ANDROID_HOME` to use another SDK directory). From the checkout, run:

```sh
./task_build_apk.sh
```

The script prompts for SDK licenses if needed and builds `target/debug/apk/barflarf.apk`, including the Java document picker and Android Auto media service. Use the script rather than `cargo apk build` directly. To install it on a USB-connected phone with USB debugging enabled, run `./task_install_apk_on_device.sh`.

On x86_64 Linux, run `./task_start_android_emulator.sh` to set up and start the API 35 `barflarf-test` virtual device. After the emulator boots, run `./task_install_apk_on_emulator.sh` in a second terminal to build and install the x86_64 APK, then open **Barflarf** in the app drawer.

The pinned Slint build needs NDK r30 (`30.0.16248370`); APKs built with older NDKs can fail at launch. To build only the native library, set `ANDROID_HOME` and `ANDROID_NDK_HOME` to the SDK and NDK directories, then run:

```sh
rustup target add aarch64-linux-android
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android26-clang"
cargo build --locked --lib --target aarch64-linux-android
```

### Android Auto

Add tracks in Barflarf on your phone first. Connect to Android Auto, then open **Barflarf → Playlist** on the head unit. The car can browse tracks for which Barflarf retained read access. Playback continues when the phone UI is closed, and the phone and car control the same player. Android Auto can play, pause, skip, and seek where the host exposes that control. Voice playback matches the displayed filename, not artist or album tags. Now Playing uses the Barflarf logo in place of album covers.

For a sideloaded debug APK, enable **Unknown sources** in [Android Auto developer settings](https://developer.android.com/training/cars/testing#allow-unknown-sources) if Barflarf doesn't appear. To test with Google's [Desktop Head Unit](https://developer.android.com/training/cars/testing/dhu), add two tracks, close the phone activity, and launch Barflarf from the head unit. Check browsing, play/pause, skipping, seeking, the logo on Now Playing, and switching between phone and car controls without restarting playback. This is Android Auto projection from the phone, not a standalone Android Automotive OS app.

## Storage

| File | Default Linux location |
| --- | --- |
| Playlist | `~/.local/share/barflarf/playlist.m3u8` |
| Config | `~/.config/barflarf/config.toml` |
| Analysis cache | `~/.cache/barflarf/analysis/` |

On Linux, Barflarf respects `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, and `XDG_CACHE_HOME`. On Android, the playlist and config live in app-private storage and analysis lives in the app cache. Barflarf creates missing config and playlist files on launch. The playlist is for internal use only; the cache can be deleted safely.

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

- **Colors** update immediately on Linux and at launch on Android. Missing or invalid values use the defaults in [`ui/player.slint`](ui/player.slint).
- **Loudness** defaults to **−14 LUFS** with a **−1 dBTP** true-peak ceiling. Target changes apply at the next track start. Tracks without cached measurements wait for analysis; if it fails, they don’t play.

## Verification

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

To also test decoding, analysis, and seeking in all five formats, install FFmpeg with `libmp3lame` and `libvorbis`, then run `cargo test --locked -- --include-ignored`.

See [SPEC.md](SPEC.md) for behavior and storage formats.
