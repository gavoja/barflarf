# Barflarf

A lightweight audio player for Linux and Android with a seekable waveform and loudness normalization. Supports MP3, FLAC, PCM WAV, Ogg Vorbis, and AAC in M4A.

![Barflarf playing a demo track](docs/player.png)

## Key bindings

| Key | Action |
| --- | --- |
| Space | Play the active row, or pause/resume the current track |
| Enter | Play the active row |
| Up / Down | Select the previous or next row |
| Shift+Up / Shift+Down | Extend or shrink the selection |
| Escape | Keep only the active row selected |
| Left / Right | Seek by 2 seconds; hold to seek silently |
| Shift+Left / Shift+Right | Seek by 10 seconds |
| Ctrl+Up / Ctrl+Down | Move the selected tracks |
| Delete | Remove the selected tracks |

## Building

### Linux

Requires Rust 1.95+, a C toolchain, `pkg-config`, and ALSA development files (`alsa-lib` on Arch, `libasound2-dev` on Debian). The file picker requires `xdg-desktop-portal` with a FileChooser backend.

```sh
cargo run --release --locked
```

Arch package (requires `base-devel`):

```sh
cd pkgbuild
makepkg -si
```

The package registers Barflarf for supported audio types in the file manager. MPRIS media controls require a D-Bus session bus.

### Android

Requires Android 8 (API 26) or newer, a JDK, the `aarch64-linux-android` Rust target, and Google's [Android command-line tools](https://developer.android.com/studio#command-line-tools-only) under `~/.local/share/android-sdk/cmdline-tools/latest` (or set `ANDROID_HOME`). The pinned Slint build needs NDK r30 (`30.0.16248370`).

```sh
./task_build_apk.sh                # Debug APK: target/debug/apk/barflarf.apk
./task_install_apk_on_device.sh    # Install on a USB-connected device
./task_start_android_emulator.sh   # Start the x86_64 emulator
./task_install_apk_on_emulator.sh  # Install on the running emulator
```

Use the scripts rather than `cargo apk build`.

Google Play release bundle (also requires `platforms;android-36`, `zip`, `unzip`, [bundletool](https://github.com/google/bundletool/releases), and the standalone [AAPT2](https://dl.google.com/dl/android/maven2/com/android/tools/build/aapt2/8.9.2-12782657/aapt2-8.9.2-12782657-linux.jar)):

```sh
./task_build_aab.sh \
  --version-code 1 --version-name 0.1.0 \
  --bundletool /path/to/bundletool-all-1.18.3.jar --aapt2 /path/to/aapt2 \
  --keystore /path/to/play-upload.p12 --key-alias upload
```

Increase `--version-code` for each upload. Passwords can be supplied via `ANDROID_UPLOAD_STORE_PASSWORD` and `ANDROID_UPLOAD_KEY_PASSWORD`. Output: `target/aab/barflarf.aab`.

### Android Auto

The phone playlist is available under Barflarf > Playlist on the head unit. For sideloaded APKs, enable "Unknown sources" in [Android Auto developer settings](https://developer.android.com/training/cars/testing#allow-unknown-sources). Test with the [Desktop Head Unit](https://developer.android.com/training/cars/testing/dhu).

## Storage

| File | Linux location |
| --- | --- |
| Playlist | `~/.local/share/barflarf/playlist.m3u8` |
| Config | `~/.config/barflarf/config.toml` |
| Analysis cache | `~/.cache/barflarf/analysis/` |

XDG overrides are respected. On Android, these live in app-private storage. The cache can be deleted safely. Cache entries are keyed by track path and validated against file size, inode, and modification/change times, so a track is reanalyzed when it is re-rendered, renamed, moved, or its tags or permissions change. A re-rendered file is picked up the next time the track starts, not on resume from pause.

## Configuration

```toml
[colors]
background = "#202020"
text = "#909090"
accent = "#00AAD4"

[playback]
target_lufs = -18
```

The default target is -14 LUFS with a -1 dBTP true-peak ceiling. Color changes apply immediately on Linux.

## Testing

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked -- --include-ignored  # Requires FFmpeg with libmp3lame and libvorbis
```

See [SPEC.md](SPEC.md) for behavior and storage formats.
