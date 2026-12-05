# Barflarf audio player

## Introduction

Barflarf audio player is an extremely lightweight and minimalistic audio player written in Rust. Linux is the desktop target; Android supports local file picking, playback, and Android Auto projection. Windows is a future target. Keep decoding, waveform generation, and loudness analysis independent of platform-specific file access and storage.

## Core features

- It should have an minimalist modern look and feel.
- At the top there should be buttons for playback (google material icons used).
- Below there should be a simple waveform - modern, composed of vertical bars centred vertically.
- There should be no progress bar, the waveform will serve its purpose.
- While no waveform is loaded, show a row of equal, low placeholder bars (`Metrics.waveform-placeholder-bar-height` in `ui/player.slint`, default 4 bar units). On Linux launch, show the first playlist track's waveform once its analysis is available, without selecting it as the current track; any track that loads replaces it. Fade the old bars out and the new bars in over 200 ms each with ease-in-out easing (`Metrics.waveform-fade`). Replace and fade the waveform only when its levels change: replaying the shown track, or reloading a modified file whose waveform is unchanged, keeps the bars on screen.
- Below the waveform there should be a playlist.
- Add tracks through the platform's file picker. On desktop, also support dragging and dropping files onto the playlist.
- Calculate waveform and loudness analysis in the background. Store results in Barflarf's local cache under the platform's per-user cache location; do not modify audio files. Reuse valid entries and recompute when an entry is missing or the source track or analysis version has changed. Key each entry by the track's path on Linux or its document URI on Android, and validate it against the file's device, inode, size, and modification and status-change times (nanosecond precision; on Android, read from the opened descriptor). Do not hash file contents. Renaming, moving, copying, or replacing a file, and metadata-only changes such as tag edits or permission changes, therefore trigger reanalysis. Check the identity when a track starts, both before and after analysis, and again when the file is opened for playback; if it changed in between, do not start playback. Resuming a paused track does not recheck it, so a re-rendered file takes effect the next time the track starts. Clearing the cache must not remove settings or the playlist.
- Waveform encoding version 3 represents the track as 4,096 equal-duration time buckets. Each bucket stores one unsigned byte: the RMS across all samples in all channels. Zero denotes silence or an empty bucket. Codes 1–255 represent −72 to +6 dBFS in equal steps, rounded to the nearest code and clamped at the endpoints. Encode the 4,096 bytes in chronological order using standard padded Base64 (5,464 characters), prefixed with `v3:`. Recompute cache entries with older encodings in the background.
- Draw the RMS envelope relative to the track's highest RMS bucket. When multiple buckets are represented by one bar, average their energy before taking the square root. When there are more bars than buckets, reuse the bucket at each bar's time without interpolating. Use three physical pixels for each bar and gap on desktop. On Android, scale the three-logical-pixel base size by the UI multiplier and device display density, then round to whole physical pixels. Resizing changes the number of bars, not their width or spacing.
- Measure each track's integrated loudness (LUFS) and maximum true peak (dBTP) using ITU-R BS.1770.
- Normalize each track toward `[playback].target_lufs` in `config.toml` (default −14 LUFS) by applying fixed gain without rewriting audio files. Use the smaller of the gain needed to reach the target and the gain allowed by a −1 dBTP true-peak ceiling. Peak-limited tracks may play below the target. Apply target changes at the next track start.
- Start playback only with valid loudness and true-peak measurements. If analysis is pending, show a status message and start automatically when it completes. Stop, Pause, or removing the requested track cancels the pending start; another playback request replaces it. If analysis fails or cannot produce valid measurements, show an error and do not play the track. Never change gain mid-track.
- Save the playlist as `playlist.m3u8` in Barflarf's persistent per-user application data location and load it on launch. Use UTF-8 M3U with one track reference per line, in playlist order. Do not write `#EXTINF` metadata in the MVP. M3U is used only for internal playlist persistence; Barflarf does not open, import, or export external playlists.
- On Android, use the system document picker and accept Open With for supported audio MIME types through `ACTION_VIEW`. Opening a file externally adds and plays it through the existing service; the in-app picker only adds it. Use granted `content://` URIs and retain read access across launches when the source allows it; otherwise keep the track for the current session only. Reject providers that do not supply a seekable descriptor. Store files and the analysis cache in app-private directories.
- Store `config.toml` in Barflarf's per-user configuration location. Resolve cache, application data, and configuration locations using platform conventions rather than hard-coding Linux paths.
- Config should be applied when changed.

## Default configuration

Colors are quoted `#RRGGBB` strings. The accent marks elapsed playback on the waveform. The defaults are defined in `ui/player.slint`; use them when `config.toml` is missing or cannot be parsed, or for any missing or invalid color. On launch, create a config template with no overrides and an empty playlist if their files are missing. Example overrides:

```toml
[colors]
background = "#18181B"
text = "#F4F4F5"
accent = "#38BDF8"
```

## Playback and controls

- Include controls in the following order: play/pause, stop, previous, next and add (use material icons from the icons folder). The play/pause button shows Pause and pauses while playback is active or waiting for analysis; otherwise it shows Play and plays.
- Stopping automatically resets the progress.
- When current track playback ends, the next track playback should start - unless the current track is the last in the playlist.
- The waveform is seekable; it acts as a progress bar altogether.
- A single Previous click resets the current track if it has progressed, or starts the previous track otherwise. A double-click starts the previous track directly. Pause audio while distinguishing the two so the current track is never briefly restarted on a double-click.
- Accent marks elaped playback.
- Playlist should be automatically saved.
- When the playlist overflows, show a non-interactive ink-colored scroll thumb flush with its right edge. Use the same width as the selection bar without reserving extra space.
- Ctrl+Up and Ctrl+Down move the selection by one row as a block, preserving its order. A selection at the edge in the direction of travel stays put.
- On desktop, dragging a playlist row selects and moves that row alone. Show the insertion position, scroll near the top or bottom edge while dragging, and commit the move only on release inside the playlist. Reordering does not interrupt playback. On Android, a long press on a row (without moving past the tap slop) starts the same drag; the row cannot be swiped away or started by that gesture, and releasing outside the playlist cancels the move.
- Adding tracks in the player does not start playback. On Linux, explicitly opening local audio files from the file manager or command line appends them to the playlist and plays the first accepted file after analysis. If Barflarf is already running, the launcher hands the files to that instance over the session bus. Installing Barflarf registers supported audio types without changing existing defaults. The Linux player exposes transport, seeking, track metadata, and volume attenuation over MPRIS. On Android, a single tap on a playlist row starts that track, or resumes it if paused. Tapping the playing row does not restart it; scrolling and swiping do not start playback.
- There is only one playlist - saved as the aforementioned `playlist.m3u8`. Items can be added to it via drag and drop or clicking the plus button.
- The plus button should open a system file picker. It should be possible to select one or more file.
- Delete removes selected rows. On Android, a deliberate right swipe removes the row where the swipe started, not the current selection. Save the updated playlist without deleting the audio file. Removing the current track stops playback; removing an unrelated row does not.
- Shift+Up and Shift+Down move the active end of the selection by one row, selecting the inclusive range from the starting row. Reversing direction shrinks the range. Plain Up and Down move one row from the active end and leave only the resulting row selected. On desktop, clicking a row selects only that row. Escape collapses the selection to its active row without moving it. One continuous accent-colored bar spans the selected rows on the left and is clipped to the playlist viewport.
- Space starts the track at the active end of the selection. If that track is already playing or paused, Space toggles pause/resume without restarting it. If that track is waiting for analysis, Space cancels the pending start.
- Left and Right seek to the previous and next two-second marks measured from the start of the current track (0:00, 0:02, 0:04, …). Skip the nearest mark in the requested direction if it is less than one second away; keep marks exactly one second away. At an exact mark, move to the adjacent mark in the requested direction. Shift+Left and Shift+Right do the same with ten-second marks (0:00, 0:10, 0:20, …), using the same one-second threshold. Clamp to the start or known end of the track. Pause audio while either seek key is held and resume on release only if playback was active.

## UI implementation

- Use [Slint](https://github.com/slint-ui/slint) for the UI, without a browser engine or WebView. Define layout and styling in `.slint` files and keep playback and analysis logic in Rust, independent of the UI.
- Update the waveform as playback progress changes. Do not continuously redraw it while playback is paused or stopped.
- Test file drops from the desktop file manager on Hyprland/Wayland and measure idle CPU and memory use with the software renderer. Treat the native file picker as a separate platform integration.
- Prototype a Slint Android build early to verify that the UI can be reused when Android support is added.

## Audio implementation

- Use [Rodio](https://docs.rs/rodio/) for audio output and playback controls, including seeking when the source supports it. Barflarf owns playlist order and track navigation. Use [CPAL](https://github.com/RustAudio/cpal) directly only if Rodio cannot meet a playback requirement.
- Use [Symphonia](https://docs.rs/symphonia/) for decoding. Enable the same codecs and containers for playback and background analysis so all supported tracks can be analyzed.
- Use [`ebur128`](https://docs.rs/ebur128/) to measure integrated loudness and true peak. On a cache miss, wait for the background analysis result before starting playback, without blocking the UI. Use a separate background decode pass to compute both the waveform and loudness for the entire track.
- For the Linux MVP, support and test MP3, FLAC, WAV (PCM), Ogg Vorbis, and AAC in M4A. Test seeking in variable-bitrate files.
- On Android (API 26+), use Rodio's AAudio output and the same Symphonia codec set as on Linux. On first play, analyze the selected document in a worker and validate cache entries against the read-only descriptor's metadata. Do not copy or rewrite source audio.
- The Android media service owns the playlist and transport independently of the phone window. Publish track title, duration, position, preparation state, and transport changes through one media session. Keep the service in the foreground during preparation and playback. On Android, including Android Auto, duck the music for duckable audio focus loss (`AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK`), such as Google Maps voice prompts. Keep playback running and the output stream open at reduced volume, then restore the previous volume when the interruption ends without changing the track's normalization gain. Pause and release the output stream for non-duckable focus loss or an unplugged output. When playback resumes after a pause, use a fresh stream and the saved position and gain. Seek on a worker without waiting for the audio output callback. If output fails or stalls, release it and let the next Play retry.
- Android Auto browses a single Playlist folder of documents with retained access, preserving order and duplicates. Expose opaque item IDs, never document URIs. Play a selected item by ID; for voice playback, match the first displayed filename containing the title or query (case-insensitive). An empty voice query resumes the current item or plays the first item. Connecting or browsing alone does not start playback. Publish the Barflarf logo as Now Playing artwork via a bundled drawable URI, without reading embedded album art.
