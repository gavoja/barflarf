use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs::{self, File},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use slint::{
    ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak,
    winit_031::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};
use url::Url;

use crate::{
    analysis::{self, Analysis, playback_gain},
    audio,
    storage::{self, CONFIG_TEMPLATE, Config, Stamp},
    ui::{self, PlayerWindow, PlaylistRow, duration_label},
};

mod mpris;

const SEEK_STEP: Duration = Duration::from_secs(2);
const SEEK_LONG_STEP: Duration = Duration::from_secs(10);
/// Seek marks closer than this in the requested direction are skipped.
const SEEK_MIN_DELTA: Duration = Duration::from_secs(1);
const SEEK_REPEAT_INTERVAL: Duration = Duration::from_millis(100);
const PREVIOUS_DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(200);

struct Storage {
    playlist: PathBuf,
    config: PathBuf,
    cache: PathBuf,
}

impl Storage {
    fn new() -> Result<Self> {
        let dirs = directories::ProjectDirs::from("", "", "Barflarf")
            .context("No per-user application directories")?;
        Ok(Self {
            playlist: dirs.data_dir().join("playlist.m3u8"),
            config: dirs.config_dir().join("config.toml"),
            cache: dirs.cache_dir().join("analysis"),
        })
    }
}

fn load_playlist(path: &Path) -> Result<Vec<PathBuf>> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    Ok(content
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| {
            if line.starts_with("file://") {
                Url::parse(line).ok()?.to_file_path().ok()
            } else if line.starts_with('/') {
                Some(PathBuf::from(line))
            } else {
                None
            }
        })
        .collect())
}

/// Paths with line breaks are stored as `file://` URLs.
fn save_playlist(path: &Path, tracks: &[PathBuf]) -> Result<()> {
    let mut text = String::new();
    for track in tracks {
        if let Some(line) = track.to_str().filter(|s| !s.contains(['\n', '\r'])) {
            text.push_str(line);
        } else {
            let url =
                Url::from_file_path(track).map_err(|()| anyhow::anyhow!("Not an absolute path"))?;
            text.push_str(url.as_str());
        }
        text.push('\n');
    }
    storage::atomic_write(path, text.as_bytes())
}

#[cfg(test)]
#[test]
fn playlist_preserves_order_duplicates_and_unusual_paths() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let playlist = dir.path().join("playlist.m3u8");
    let tracks = ["/audio/é.flac", "/audio/line\nbreak.wav", "/audio/é.flac"].map(PathBuf::from);
    save_playlist(&playlist, &tracks)?;
    assert_eq!(load_playlist(&playlist)?, tracks);
    assert!(!fs::read_to_string(playlist)?.contains("#EXTINF"));
    Ok(())
}

struct Player {
    ui: Weak<PlayerWindow>,
    storage: Storage,
    config: Config,
    tracks: Vec<PathBuf>,
    track_durations: HashMap<PathBuf, Duration>,
    cursor: Option<usize>,
    selection_anchor: Option<usize>,
    current: Option<usize>,
    audio: audio::Audio,
    media: Option<mpris::Publisher>,
    track_serial: u64,
    volume: f64,
    gain: f32,
    playing: bool,
    seek_keys: [bool; 2],
    last_seek_step: Option<Instant>,
    duration: Option<Duration>,
    previous_timer: Timer,
    progress_timer: Timer,
    job_tx: mpsc::Sender<Job>,
    pending: HashSet<Job>,
    pending_start: Option<PendingStart>,
    /// Idle waveform of the first playlist track, shown at launch until a track loads.
    preview: Option<Job>,
    /// Levels last sent to the UI; an unchanged waveform is not resent, so it does not fade.
    shown_levels: Vec<f32>,
    picker_open: bool,
}

#[derive(Clone, Copy)]
struct PendingStart {
    index: usize,
    stamp: Stamp,
    playing: bool,
}

type Job = (PathBuf, Stamp);
type Controller = Rc<RefCell<Player>>;

impl Player {
    fn ui(&self) -> PlayerWindow {
        self.ui.unwrap()
    }

    fn status(&self, message: impl Into<slint::SharedString>) {
        self.ui().set_status(message.into());
    }

    fn publish_tracks(&self) {
        let rows: Vec<PlaylistRow> = self
            .tracks
            .iter()
            .map(|path| PlaylistRow {
                title: path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .as_ref()
                    .into(),
                duration: self
                    .track_durations
                    .get(path)
                    .copied()
                    .map_or_else(SharedString::default, duration_label),
            })
            .collect();
        let ui = self.ui();
        ui.set_tracks(ModelRc::new(VecModel::from(rows)));
        self.publish_selection();
        ui.set_current(self.current.map_or(-1, |i| i as i32));
    }

    fn publish_selection(&self) {
        let ui = self.ui();
        ui.set_selection_anchor(self.selection_anchor.map_or(-1, |i| i as i32));
        ui.set_selected(self.selected_track().map_or(-1, |i| i as i32));
    }

    fn set_track_duration(&mut self, path: &Path, duration: Duration) {
        if self.track_durations.get(path) == Some(&duration) {
            return;
        }
        let mut matches = self
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| *track == path)
            .peekable();
        if matches.peek().is_none() {
            return;
        }
        self.track_durations.insert(path.to_owned(), duration);
        let rows = self.ui().get_tracks();
        let label = duration_label(duration);
        for (index, _) in matches {
            if let Some(mut row) = rows.row_data(index) {
                row.duration = label.clone();
                rows.set_row_data(index, row);
            }
        }
    }

    fn save(&self) {
        if let Err(err) = save_playlist(&self.storage.playlist, &self.tracks) {
            self.status(format!("Cannot save playlist: {err}"));
        }
    }

    fn add(&mut self, paths: Vec<PathBuf>) {
        let start = self.tracks.len();
        self.tracks.extend(paths.into_iter().filter(|path| {
            path.is_absolute()
                && path.is_file()
                && !path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
                    s.eq_ignore_ascii_case("m3u8") || s.eq_ignore_ascii_case("m3u")
                })
        }));
        if start == self.tracks.len() {
            return;
        }
        if self.pending_start.is_none() {
            self.status("");
        }
        if self.cursor.is_none() {
            self.cursor = Some(start);
            self.selection_anchor = self.cursor;
        }
        self.publish_tracks();
        self.save();
        for i in start..self.tracks.len() {
            self.queue(i);
        }
    }

    fn select(&mut self, idx: usize) {
        if idx < self.tracks.len() {
            self.cursor = Some(idx);
            self.selection_anchor = self.cursor;
            self.publish_selection();
        }
    }

    fn move_selection(&mut self, delta: i32, extend: bool) {
        let Some(from) = self.cursor else { return };
        let to = neighbor(from, delta, self.tracks.len());
        if !extend {
            self.select(to.unwrap_or(from));
        } else if let Some(to) = to {
            self.selection_anchor = self.selection_anchor.or(Some(from));
            self.cursor = Some(to);
            self.publish_selection();
        }
    }

    fn set_selection_active(&mut self, active: bool) {
        self.selection_anchor = if active {
            self.selection_anchor.or(self.cursor)
        } else {
            None
        };
        self.publish_selection();
    }

    fn selected_track(&self) -> Option<usize> {
        self.selection_anchor.and(self.cursor)
    }

    fn selection_range(&self) -> Option<Range<usize>> {
        let selected = self.cursor?;
        let anchor = self.selection_anchor?;
        Some(selected.min(anchor)..selected.max(anchor) + 1)
    }

    fn reorder(&mut self, delta: i32) {
        let Some(range) = self.selection_range().filter(|_| delta != 0) else {
            return;
        };
        let edge = if delta < 0 {
            range.start
        } else {
            range.end - 1
        };
        let Some(destination) = neighbor(edge, delta, self.tracks.len()) else {
            return;
        };
        let span = range.start.min(destination)..range.end.max(destination + 1);
        if delta < 0 {
            self.tracks[span.clone()].rotate_right(range.len());
        } else {
            self.tracks[span.clone()].rotate_left(range.len());
        }
        let moved = |i| {
            if range.contains(&i) {
                i.checked_add_signed(delta as isize).unwrap()
            } else if !span.contains(&i) {
                i
            } else if delta < 0 {
                i + range.len()
            } else {
                i - range.len()
            }
        };
        self.current = self.current.map(moved);
        if let Some(pending) = &mut self.pending_start {
            pending.index = moved(pending.index);
        }
        self.cursor = self.cursor.map(moved);
        self.selection_anchor = self.selection_anchor.map(moved);
        self.publish_tracks();
        self.save();
    }

    fn remove(&mut self) {
        let Some(range) = self.selection_range() else {
            return;
        };
        self.tracks.drain(range.clone());
        let remaining: HashSet<_> = self.tracks.iter().collect();
        self.track_durations
            .retain(|path, _| remaining.contains(path));
        if let Some((path, _)) = &self.preview
            && !remaining.contains(path)
        {
            self.preview = None;
            if self.current.is_none() {
                self.waveform(None);
            }
        }
        let shifted = |i| if i >= range.end { i - range.len() } else { i };
        if let Some(pending) = &mut self.pending_start {
            if range.contains(&pending.index) {
                self.cancel_pending_start();
            } else {
                pending.index = shifted(pending.index);
            }
        }
        if self.current.is_some_and(|i| range.contains(&i)) {
            self.stop();
            self.clear_current();
        } else {
            self.current = self.current.map(shifted);
        }
        self.cursor = self
            .tracks
            .len()
            .checked_sub(1)
            .map(|last| range.start.min(last));
        self.selection_anchor = self.cursor;
        self.publish_tracks();
        self.save();
    }

    fn queue(&mut self, index: usize) {
        let path = &self.tracks[index];
        if let Ok(stamp) = Stamp::read(path) {
            self.enqueue(path.clone(), stamp);
        }
    }

    fn enqueue(&mut self, path: PathBuf, stamp: Stamp) {
        let job = (path, stamp);
        if self.pending.insert(job.clone()) {
            let _ = self.job_tx.send(job);
        }
    }

    fn waveform(&mut self, data: Option<&Analysis>) {
        let levels = data.map_or_else(Vec::new, Analysis::levels);
        if levels == self.shown_levels {
            return;
        }
        self.shown_levels.clone_from(&levels);
        self.ui()
            .set_rms_levels(ModelRc::new(VecModel::from(levels)));
    }

    fn progress(&self, pos: Duration) {
        ui::show_position(&self.ui(), pos, self.duration.unwrap_or_default());
    }

    fn seeking(&self) -> bool {
        self.seek_keys.contains(&true)
    }

    fn show_preview(&mut self) {
        self.preview = self
            .tracks
            .first()
            .and_then(|path| Some((path.clone(), Stamp::read(path).ok()?)));
        if let Some((path, stamp)) = self.preview.clone() {
            self.enqueue(path, stamp);
        }
    }

    fn preview_ready(&mut self, job: &Job, data: &Analysis) {
        if self.preview.as_ref() == Some(job) && self.transport_index().is_none() {
            self.waveform(Some(data));
        }
    }

    fn cancel_pending_start(&mut self) {
        if self.pending_start.take().is_some() {
            self.status("");
            self.publish_playing();
        }
    }

    /// Shows Pause on the play button while playback is intended or a start is pending.
    fn publish_playing(&self) {
        self.ui()
            .set_playing(self.playing || self.pending_start.is_some_and(|p| p.playing));
    }

    fn transport_index(&self) -> Option<usize> {
        self.pending_start
            .map(|pending| pending.index)
            .or(self.current)
    }

    fn stop(&mut self) {
        self.cancel_pending_start();
        self.playing = false;
        self.publish_playing();
        self.audio.stop();
        self.previous_timer.stop();
        self.progress_timer.stop();
        self.progress(Duration::ZERO);
    }

    fn clear_current(&mut self) {
        self.clear_current_track();
        self.waveform(None);
    }

    /// Clears the current track but leaves its waveform on screen.
    fn clear_current_track(&mut self) {
        self.preview = None;
        self.current = None;
        self.duration = None;
        self.ui().set_current(-1);
        self.progress(Duration::ZERO);
    }

    /// Path of the track whose waveform is on screen, if any.
    fn shown_path(&self) -> Option<&PathBuf> {
        self.current
            .map(|i| &self.tracks[i])
            .or(self.preview.as_ref().map(|(path, _)| path))
    }

    fn request_start(&mut self, index: usize, playing: bool) -> Result<()> {
        self.cancel_pending_start();
        let path = self.tracks[index].clone();
        let stamp =
            Stamp::read(&path).with_context(|| format!("Cannot open {}", path.display()))?;
        if let Some(data) = storage::load_analysis(
            &self.storage.cache,
            path.as_os_str().as_encoded_bytes(),
            stamp,
        ) {
            return self.load(index, stamp, &data, playing);
        }
        // A modified file keeps its waveform until analysis shows whether the levels changed.
        let same_track = self.shown_path() == Some(&path);
        self.stop();
        if same_track {
            self.clear_current_track();
        } else {
            self.clear_current();
        }
        if self.selection_anchor == self.cursor {
            self.select(index);
        }
        self.pending_start = Some(PendingStart {
            index,
            stamp,
            playing,
        });
        self.publish_playing();
        self.status("Analyzing loudness before playback…");
        self.enqueue(path, stamp);
        Ok(())
    }

    fn load(&mut self, index: usize, stamp: Stamp, data: &Analysis, playing: bool) -> Result<()> {
        let path = self.tracks[index].clone();
        let gain = playback_gain(data, self.config.target_lufs)?;
        let file = File::open(&path).with_context(|| format!("Cannot open {}", path.display()))?;
        ensure!(
            Stamp::from(file.metadata()?) == stamp,
            "Track changed before playback; try again"
        );
        let source = audio::decode(file, &path)
            .with_context(|| format!("Cannot decode {}", path.display()))?;
        self.audio
            .start(
                source,
                gain * self.volume as f32,
                !playing || self.seeking(),
            )
            .context("Cannot open audio output")?;
        self.gain = gain;
        self.track_serial += 1;
        self.playing = playing;
        self.publish_playing();
        self.preview = None;
        self.current = Some(index);
        if self.selection_anchor == self.cursor {
            self.select(index);
        }
        self.ui().set_current(index as i32);
        self.duration = Some(data.duration);
        self.set_track_duration(&path, data.duration);
        self.waveform(Some(data));
        self.progress(Duration::ZERO);
        Ok(())
    }

    fn seek(&self, fraction: f32) {
        if let Some(duration) = self.duration {
            self.seek_to(duration.mul_f64(fraction.clamp(0.0, 1.0) as f64));
        }
    }

    fn seek_step(&self, step: Duration, forward: bool) {
        if let Some(sink) = &self.audio.sink {
            self.seek_to(seek_step_target(
                sink.get_pos(),
                self.duration,
                step,
                forward,
            ));
        }
    }

    fn seek_to(&self, pos: Duration) {
        if let Some(sink) = &self.audio.sink {
            match sink.try_seek(pos) {
                Ok(()) => {
                    self.progress(pos);
                    self.media_seeked(pos);
                }
                Err(err) => self.status(format!("Seek failed: {err}")),
            }
        }
    }
}

fn seek_step_target(
    position: Duration,
    duration: Option<Duration>,
    step: Duration,
    forward: bool,
) -> Duration {
    let seconds = position.as_secs();
    let boundary = Duration::from_secs(seconds - seconds % step.as_secs());
    let offset = position - boundary;
    let target = if forward {
        let next = boundary.saturating_add(step);
        if step - offset < SEEK_MIN_DELTA {
            next.saturating_add(step)
        } else {
            next
        }
    } else if offset < SEEK_MIN_DELTA {
        boundary.saturating_sub(step)
    } else {
        boundary
    };
    target.min(duration.unwrap_or(Duration::MAX))
}

#[cfg(test)]
#[test]
fn seek_steps_skip_marks_less_than_one_second_away() {
    for (millis, backward, forward) in [
        (94_000, 92, 96),
        (94_900, 92, 96),
        (94_999, 92, 96),
        (95_000, 94, 96),
        (95_001, 94, 98),
        (95_100, 94, 98),
    ] {
        let position = Duration::from_millis(millis);
        assert_eq!(
            seek_step_target(position, None, SEEK_STEP, false),
            Duration::from_secs(backward)
        );
        assert_eq!(
            seek_step_target(position, None, SEEK_STEP, true),
            Duration::from_secs(forward)
        );
    }
}

#[cfg(test)]
#[test]
fn long_seek_steps_skip_marks_less_than_one_second_away() {
    for (millis, backward, forward) in [
        (90_000, 80, 100),
        (90_999, 80, 100),
        (91_000, 90, 100),
        (95_000, 90, 100),
        (99_000, 90, 100),
        (99_001, 90, 110),
    ] {
        let position = Duration::from_millis(millis);
        assert_eq!(
            seek_step_target(position, None, SEEK_LONG_STEP, false),
            Duration::from_secs(backward)
        );
        assert_eq!(
            seek_step_target(position, None, SEEK_LONG_STEP, true),
            Duration::from_secs(forward)
        );
    }
}

#[cfg(test)]
#[test]
fn seek_steps_move_in_both_directions_and_respect_track_bounds() {
    let pos = SEEK_STEP * 3;
    let end = pos + SEEK_STEP / 2;
    let target =
        |position, duration, forward| seek_step_target(position, duration, SEEK_STEP, forward);
    assert_eq!(target(pos, None, true), pos + SEEK_STEP);
    assert_eq!(target(pos, Some(end), false), pos - SEEK_STEP);
    assert_eq!(target(pos, Some(end), true), end);
    assert_eq!(target(end, Some(end), false), pos);
    let late = end + Duration::from_millis(100);
    let late_end = end + Duration::from_millis(1500);
    assert_eq!(target(late, Some(late_end), true), late_end);
    assert_eq!(
        target(Duration::from_millis(900), None, false),
        Duration::ZERO
    );
    assert_eq!(target(Duration::ZERO, None, false), Duration::ZERO);
    assert_eq!(
        seek_step_target(Duration::from_secs(5), None, SEEK_LONG_STEP, false),
        Duration::ZERO
    );
}

fn neighbor(index: usize, delta: i32, len: usize) -> Option<usize> {
    index
        .checked_add_signed(delta as isize)
        .filter(|&i| i < len)
}

fn next_index(player: &Player) -> Option<usize> {
    player
        .transport_index()
        .or(player.selected_track())
        .and_then(|i| neighbor(i, 1, player.tracks.len()))
}

fn open_files(state: &Controller, paths: Vec<PathBuf>) {
    let mut player = state.borrow_mut();
    let first = player.tracks.len();
    player.add(paths);
    if player.tracks.len() > first {
        player.select(first);
        drop(player);
        start(state, first);
    }
}

fn watch_progress(state: &Controller) {
    let weak = Rc::downgrade(state);
    state.borrow().progress_timer.start(
        TimerMode::Repeated,
        Duration::from_millis(50),
        move || {
            let Some(state) = weak.upgrade() else { return };
            let mut player = state.borrow_mut();
            let Some(sink) = &player.audio.sink else {
                return;
            };
            if !sink.empty() {
                player.progress(sink.get_pos());
                return;
            }
            let next = player
                .current
                .and_then(|i| neighbor(i, 1, player.tracks.len()));
            if let Some(next) = next {
                if let Err(err) = player.request_start(next, true) {
                    player.stop();
                    player.status(format!("{err:#}"));
                }
            } else {
                player.stop();
            }
            player.publish_media();
        },
    );
}

fn start(state: &Controller, index: usize) {
    load_track(state, index, true);
}

fn load_track(state: &Controller, index: usize, playing: bool) {
    {
        let mut player = state.borrow_mut();
        player.previous_timer.stop();
        player.status("");
        if let Err(err) = player.request_start(index, playing) {
            player.status(format!("{err:#}"));
        }
    }
    sync_playback(state);
}

fn play(state: &Controller) {
    let player = state.borrow();
    let target = player.selected_track().or(player.current);
    if player.audio.sink.is_some() && target == player.current {
        drop(player);
        set_playing(state, true);
    } else if let Some(index) = target {
        drop(player);
        start(state, index);
    }
}

fn set_playing(state: &Controller, playing: bool) {
    {
        let mut player = state.borrow_mut();
        if !playing {
            player.cancel_pending_start();
        }
        player.playing = playing;
        player.publish_playing();
    }
    sync_playback(state);
}

fn sync_playback(state: &Controller) {
    let player = state.borrow();
    player.publish_media();
    let Some(sink) = &player.audio.sink else {
        return;
    };
    if player.playing && !player.seeking() && !player.previous_timer.running() {
        sink.play();
        if !player.progress_timer.running() {
            drop(player);
            watch_progress(state);
        }
    } else {
        sink.pause();
        player.progress_timer.stop();
        player.progress(sink.get_pos());
    }
}

fn previous(state: &Controller) {
    let player = state.borrow();
    if player.pending_start.is_some() {
        let index = previous_index(&player);
        drop(player);
        if let Some(index) = index {
            start(state, index);
        }
        return;
    }
    if player.previous_timer.running() {
        drop(player);
        finish_previous(state, true);
        return;
    }
    let prefer_previous = !player
        .audio
        .sink
        .as_ref()
        .is_some_and(|sink| sink.get_pos() > Duration::ZERO);
    if prefer_previous && previous_index(&player).is_none() {
        return;
    }
    // Leave the playhead untouched until we know whether this is a single click.
    let weak = Rc::downgrade(state);
    player.previous_timer.start(
        TimerMode::SingleShot,
        PREVIOUS_DOUBLE_CLICK_INTERVAL,
        move || {
            if let Some(state) = weak.upgrade() {
                finish_previous(&state, prefer_previous);
            }
        },
    );
    drop(player);
    sync_playback(state);
}

fn previous_index(player: &Player) -> Option<usize> {
    player
        .transport_index()
        .or(player.selected_track())
        .and_then(|i| neighbor(i, -1, player.tracks.len()))
}

fn finish_previous(state: &Controller, prefer_previous: bool) {
    let player = state.borrow();
    player.previous_timer.stop();
    if prefer_previous && let Some(index) = previous_index(&player) {
        drop(player);
        start(state, index);
        return;
    }
    player.seek_to(Duration::ZERO);
    drop(player);
    sync_playback(state);
}

fn seek_key(state: &Controller, forward: bool, pressed: bool, long: bool) {
    let (changed, step) = {
        let mut player = state.borrow_mut();
        let was_seeking = player.seeking();
        let was_pressed = std::mem::replace(&mut player.seek_keys[usize::from(forward)], pressed);
        // Seeks are synchronous. Leave room to process redraws and key releases.
        let step = pressed
            && (!was_pressed
                || player
                    .last_seek_step
                    .is_none_or(|last| last.elapsed() >= SEEK_REPEAT_INTERVAL));
        (was_seeking != player.seeking(), step)
    };
    if changed {
        sync_playback(state);
    }
    if step {
        let mut player = state.borrow_mut();
        let step = if long { SEEK_LONG_STEP } else { SEEK_STEP };
        player.seek_step(step, forward);
        player.last_seek_step = Some(Instant::now());
    }
}

fn bind(ui: &PlayerWindow, state: &Controller, picked: mpsc::Sender<Vec<PathBuf>>) {
    macro_rules! callback {
        ($name:ident, |$p:ident $(, $arg:ident)*| $body:expr) => {{
            let $p = Rc::clone(state);
            ui.$name(move |$($arg),*| {
                $body;
                $p.borrow().publish_media();
            });
        }};
    }
    callback!(on_play, |s| play(&s));
    callback!(on_pause, |s| set_playing(&s, false));
    callback!(on_stop, |s| s.borrow_mut().stop());
    callback!(on_toggle, |s| {
        let should_pause = {
            let player = s.borrow();
            let target = player.selected_track().or(player.transport_index());
            (target == player.current && player.playing)
                || player
                    .pending_start
                    .is_some_and(|pending| pending.playing && target == Some(pending.index))
        };
        if should_pause {
            set_playing(&s, false);
        } else {
            play(&s);
        }
    });
    callback!(on_next, |s| {
        let next = next_index(&s.borrow());
        if let Some(i) = next {
            start(&s, i);
        }
    });
    callback!(on_previous, |s| previous(&s));
    callback!(on_seek, |s, frac| s.borrow().seek(frac));
    callback!(on_seek_key, |s, forward, pressed, long| seek_key(
        &s, forward, pressed, long
    ));
    callback!(on_select, |s, idx| s.borrow_mut().select(idx as usize));
    callback!(on_activate, |s, idx| {
        if (idx as usize) < s.borrow().tracks.len() {
            start(&s, idx as usize);
        }
    });
    callback!(on_move_selection, |s, delta, extend| s
        .borrow_mut()
        .move_selection(delta, extend));
    callback!(on_set_selection_active, |s, active| s
        .borrow_mut()
        .set_selection_active(active));
    callback!(on_reorder, |s, delta| s.borrow_mut().reorder(delta));
    callback!(on_remove, |s| s.borrow_mut().remove());
    callback!(on_add, |s| {
        let mut player = s.borrow_mut();
        if player.picker_open {
            return;
        }
        player.picker_open = true;
        let dialog = rfd::FileDialog::new()
            .set_title("Add audio to Barflarf")
            .add_filter("Audio files", &["mp3", "flac", "wav", "ogg", "oga", "m4a"])
            .add_filter("All files", &["*"])
            .set_parent(&player.ui().window().window_handle());
        let weak = player.ui.clone();
        let picked = picked.clone();
        std::thread::spawn(move || {
            let paths = dialog.pick_files().unwrap_or_default();
            if picked.send(paths).is_ok() {
                let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_picker_ready());
            }
        });
    });
}

fn analyze_job(cache: &Path, path: &Path, stamp: Stamp) -> Result<Analysis> {
    if let Some(cached) = storage::load_analysis(cache, path.as_os_str().as_encoded_bytes(), stamp)
    {
        return Ok(cached);
    }
    let file = File::open(path)?;
    ensure!(
        Stamp::from(file.metadata()?) == stamp,
        "Track changed before analysis"
    );
    let ext = path.extension().and_then(|ext| ext.to_str());
    let result = analysis::analyze(Box::new(file), ext, &mut tempfile::tempfile()?, |_| Ok(()))?;
    ensure!(Stamp::read(path)? == stamp, "Track changed during analysis");
    if let Err(err) =
        storage::save_analysis(cache, path.as_os_str().as_encoded_bytes(), stamp, &result)
    {
        eprintln!("Barflarf cache: {err:#}");
    }
    Ok(result)
}

pub fn run() -> Result<()> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()?;
    slint::set_xdg_app_id("barflarf")?;
    let paths = std::env::args_os()
        .skip(1)
        .map(std::path::absolute)
        .collect::<std::io::Result<Vec<_>>>()?;
    let connection = match mpris::connect() {
        Ok(connection) => Some(connection),
        Err(zbus::Error::NameTaken) => return mpris::forward(&paths),
        Err(err) => {
            eprintln!("Barflarf MPRIS unavailable: {err}");
            None
        }
    };
    let ui = PlayerWindow::new()?;
    ui::bind_waveform(&ui);
    let storage = Storage::new()?;
    for (name, path, contents) in [
        ("config", &storage.config, CONFIG_TEMPLATE.as_bytes()),
        ("playlist", &storage.playlist, &b""[..]),
    ] {
        if let Err(err) = storage::initialize_file(path, contents) {
            ui.set_status(format!("Cannot create {name}: {err}").into());
        }
    }
    let playlist = load_playlist(&storage.playlist);
    if let Err(err) = &playlist {
        ui.set_status(format!("Cannot load playlist: {err}").into());
    }
    let tracks = playlist.unwrap_or_default();
    let (job_tx, jobs) = mpsc::channel::<Job>();
    let cache = storage.cache.clone();
    let (results, result_rx) = mpsc::channel::<(Job, Result<Analysis>)>();
    let weak = ui.as_weak();
    std::thread::Builder::new()
        .name("barflarf-analysis".into())
        .spawn(move || {
            for (path, stamp) in jobs {
                let result = analyze_job(&cache, &path, stamp);
                if results.send(((path, stamp), result)).is_err()
                    || weak
                        .upgrade_in_event_loop(|ui| ui.invoke_analysis_ready())
                        .is_err()
                {
                    break;
                }
            }
        })?;
    let state = Rc::new(RefCell::new(Player {
        ui: ui.as_weak(),
        storage,
        config: Config::default(),
        cursor: (!tracks.is_empty()).then_some(0),
        selection_anchor: (!tracks.is_empty()).then_some(0),
        tracks,
        track_durations: HashMap::new(),
        current: None,
        audio: audio::Audio::default(),
        media: None,
        track_serial: 0,
        volume: 1.0,
        gain: 1.0,
        playing: false,
        seek_keys: [false; 2],
        last_seek_step: None,
        duration: None,
        previous_timer: Timer::default(),
        progress_timer: Timer::default(),
        job_tx,
        pending: HashSet::new(),
        pending_start: None,
        preview: None,
        shown_levels: Vec::new(),
        picker_open: false,
    }));
    if let Some(connection) = connection {
        mpris::attach(&state, connection)?;
    }
    let (picked, picker_rx) = mpsc::channel();
    bind(&ui, &state, picked);
    ui.on_analysis_ready({
        let state = Rc::clone(&state);
        move || {
            let mut p = state.borrow_mut();
            let mut started = false;
            for (job, result) in result_rx.try_iter() {
                p.pending.remove(&job);
                if let Ok(analysis) = &result {
                    p.set_track_duration(&job.0, analysis.duration);
                    p.preview_ready(&job, analysis);
                }
                if let Some(PendingStart {
                    index,
                    stamp,
                    playing,
                }) = p.pending_start
                    && p.tracks[index] == job.0
                    && stamp == job.1
                {
                    p.cancel_pending_start();
                    match result
                        .context("Cannot analyze track for normalization")
                        .and_then(|data| p.load(index, stamp, &data, playing))
                    {
                        Ok(()) => started = true,
                        Err(err) => {
                            if p.current.is_none() {
                                p.waveform(None);
                            }
                            p.status(format!("{err:#}"));
                        }
                    }
                }
            }
            p.publish_media();
            drop(p);
            if started {
                sync_playback(&state);
            }
        }
    });
    ui.on_picker_ready({
        let state = Rc::clone(&state);
        move || {
            let mut p = state.borrow_mut();
            p.picker_open = false;
            for paths in picker_rx.try_iter() {
                p.add(paths);
            }
            p.publish_media();
        }
    });
    ui.set_file_drops_enabled(true);
    ui.on_has_dropped_files(|data| data.has_file_paths());
    ui.on_drop_files({
        let state = Rc::clone(&state);
        move |data| {
            let Ok(paths) = data.file_paths() else {
                return false;
            };
            let mut player = state.borrow_mut();
            let before = player.tracks.len();
            player.add(paths.map(Path::to_path_buf).collect());
            player.publish_media();
            player.tracks.len() > before
        }
    });
    ui.show()?;
    ui.window().on_winit_window_event({
        let state = Rc::clone(&state);
        move |_, event| {
            if matches!(event, WindowEvent::Focused(false)) && state.borrow().seeking() {
                // The window may not receive key releases after losing focus.
                state.borrow_mut().seek_keys = [false; 2];
                sync_playback(&state);
            }
            EventResult::Propagate
        }
    });
    {
        let mut p = state.borrow_mut();
        p.publish_tracks();
        p.show_preview();
        for i in 0..p.tracks.len() {
            p.queue(i);
        }
        p.publish_media();
    }
    let config = state.borrow().storage.config.clone();
    let defaults = ui::default_colors(&ui);
    let weak = ui.as_weak();
    let config_state = Rc::clone(&state);
    let apply = move || {
        let settings = Config::parse(&fs::read_to_string(&config).unwrap_or_default());
        let colors = settings.colors;
        let previous = std::mem::replace(&mut config_state.borrow_mut().config, settings);
        if previous.colors != colors {
            ui::apply_colors(&weak.unwrap(), defaults, colors);
        }
    };
    apply();
    open_files(&state, paths);
    let config_timer = Timer::default();
    config_timer.start(TimerMode::Repeated, Duration::from_millis(500), apply);
    slint::run_event_loop()?;
    Ok(())
}
