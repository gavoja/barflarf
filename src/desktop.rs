mod audio;
mod storage;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs::{self, File},
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use rodio::Source;
use slint::{
    Color, ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak,
    winit_030::{
        EventResult, SlintEvent, WinitWindowAccessor,
        winit::{event::WindowEvent, event_loop::EventLoop, platform::x11::EventLoopBuilderExtX11},
    },
};

use crate::{
    PlayerWindow, PlaylistRow,
    analysis::{self, Analysis},
};
use storage::{CONFIG_TEMPLATE, Config, Stamp, Storage};

const SEEK_STEP: Duration = Duration::from_secs(2);
const SEEK_REPEAT_INTERVAL: Duration = Duration::from_millis(100);
const PREVIOUS_DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(200);

struct Player {
    ui: Weak<PlayerWindow>,
    storage: Storage,
    config: Config,
    tracks: Vec<PathBuf>,
    track_durations: HashMap<PathBuf, Duration>,
    selected: Option<usize>,
    current: Option<usize>,
    current_stamp: Option<Stamp>,
    audio: audio::Audio,
    playing: bool,
    seek_keys: [bool; 2],
    last_seek_step: Option<Instant>,
    duration: Option<Duration>,
    previous_timer: Timer,
    progress_timer: Timer,
    job_tx: mpsc::Sender<Job>,
    pending: HashSet<Job>,
    picker_open: bool,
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
        ui.set_selected(self.selected.map_or(-1, |i| i as i32));
        ui.set_current(self.current.map_or(-1, |i| i as i32));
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
        if let Err(err) = storage::save_playlist(&self.storage.playlist, &self.tracks) {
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
        self.status("");
        self.selected = self.selected.or(Some(start));
        self.publish_tracks();
        self.save();
        for i in start..self.tracks.len() {
            self.queue(i);
        }
    }

    fn select(&mut self, idx: usize) {
        if idx < self.tracks.len() {
            self.selected = Some(idx);
            self.ui().set_selected(idx as i32);
        }
    }

    fn reorder(&mut self, delta: i32) {
        let Some(from) = self.selected else { return };
        let Some(to) = neighbor(from, delta, self.tracks.len()) else {
            return;
        };
        self.tracks.swap(from, to);
        self.current = self.current.map(|i| {
            if i == from {
                to
            } else if i == to {
                from
            } else {
                i
            }
        });
        self.selected = Some(to);
        self.publish_tracks();
        self.save();
    }

    fn remove(&mut self) {
        let Some(idx) = self.selected else { return };
        let path = self.tracks.remove(idx);
        if !self.tracks.contains(&path) {
            self.track_durations.remove(&path);
        }
        if self.current == Some(idx) {
            self.stop();
            self.current = None;
            self.current_stamp = None;
            self.duration = None;
            self.waveform(None);
            self.progress(Duration::ZERO);
        } else if let Some(i) = self.current.filter(|&i| i > idx) {
            self.current = Some(i - 1);
        }
        self.selected = self.tracks.len().checked_sub(1).map(|last| idx.min(last));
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

    fn waveform(&self, data: Option<&Analysis>) {
        let levels = data.map_or_else(Vec::new, |d| {
            d.waveform
                .iter()
                .map(|&[rms, _]| analysis::decode_waveform_level(rms))
                .collect::<Vec<_>>()
        });
        self.ui()
            .set_rms_levels(ModelRc::new(VecModel::from(levels)));
    }

    fn progress(&self, pos: Duration) {
        let frac = self.duration.map_or(0.0, |d| {
            (pos.as_secs_f32() / d.as_secs_f32()).clamp(0.0, 1.0)
        });
        let ui = self.ui();
        if ui.get_progress() != frac {
            ui.set_progress(frac);
        }
        let seconds = pos.as_secs().min(i32::MAX as u64) as i32;
        if ui.get_elapsed_seconds() != seconds {
            ui.set_elapsed_seconds(seconds);
        }
    }

    fn seeking(&self) -> bool {
        self.seek_keys.contains(&true)
    }

    fn stop(&mut self) {
        self.playing = false;
        self.audio.stop();
        self.previous_timer.stop();
        self.progress_timer.stop();
        self.progress(Duration::ZERO);
    }

    fn load(&mut self, index: usize) -> Result<()> {
        let path = self.tracks[index].clone();
        let file = File::open(&path).with_context(|| format!("Cannot open {}", path.display()))?;
        let stamp = Stamp::from(file.metadata()?);
        let cached = storage::load_analysis(&self.storage.cache, &path, stamp);
        let source = audio::decode(file, &path)
            .with_context(|| format!("Cannot decode {}", path.display()))?;
        let duration = cached
            .as_ref()
            .map(|m| m.duration)
            .or(source.total_duration())
            .filter(|d| !d.is_zero());
        let gain = cached.as_ref().map_or(1.0, |m| {
            analysis::normalization_gain(m.lufs, m.dbtp, self.config.target_lufs)
        });
        self.audio
            .start(source, gain, self.seeking())
            .context("Cannot open audio output")?;
        self.playing = true;
        self.current = Some(index);
        self.current_stamp = Some(stamp);
        self.select(index);
        self.ui().set_current(index as i32);
        self.duration = duration;
        if let Some(duration) = duration {
            self.set_track_duration(&path, duration);
        }
        self.waveform(cached.as_ref());
        self.progress(Duration::ZERO);
        if cached.is_none() {
            self.enqueue(path, stamp);
        }
        Ok(())
    }

    fn seek(&self, fraction: f32) {
        if let Some(duration) = self.duration {
            self.seek_to(duration.mul_f64(fraction.clamp(0.0, 1.0) as f64));
        }
    }

    fn seek_step(&self, forward: bool) {
        if let Some(sink) = &self.audio.sink {
            self.seek_to(seek_step_target(sink.get_pos(), self.duration, forward));
        }
    }

    fn seek_to(&self, pos: Duration) {
        if let Some(sink) = &self.audio.sink {
            match sink.try_seek(pos) {
                Ok(()) => self.progress(pos),
                Err(err) => self.status(format!("Seek failed: {err}")),
            }
        }
    }
}

fn seek_step_target(position: Duration, duration: Option<Duration>, forward: bool) -> Duration {
    let seconds = position.as_secs();
    let boundary = Duration::from_secs(seconds - seconds % SEEK_STEP.as_secs());
    let offset = position - boundary;
    let min_delta = SEEK_STEP / 2;
    let target = if forward {
        let next = boundary.saturating_add(SEEK_STEP);
        if SEEK_STEP - offset < min_delta {
            next.saturating_add(SEEK_STEP)
        } else {
            next
        }
    } else if offset < min_delta {
        boundary.saturating_sub(SEEK_STEP)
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
            seek_step_target(position, None, false),
            Duration::from_secs(backward)
        );
        assert_eq!(
            seek_step_target(position, None, true),
            Duration::from_secs(forward)
        );
    }
}

#[cfg(test)]
#[test]
fn seek_steps_move_in_both_directions_and_respect_track_bounds() {
    let pos = SEEK_STEP * 3;
    let end = pos + SEEK_STEP / 2;
    assert_eq!(seek_step_target(pos, None, true), pos + SEEK_STEP);
    assert_eq!(seek_step_target(pos, Some(end), false), pos - SEEK_STEP);
    assert_eq!(seek_step_target(pos, Some(end), true), end);
    assert_eq!(seek_step_target(end, Some(end), false), pos);
    let late = end + Duration::from_millis(100);
    let late_end = end + Duration::from_millis(1500);
    assert_eq!(seek_step_target(late, Some(late_end), true), late_end);
    assert_eq!(
        seek_step_target(Duration::from_millis(900), None, false),
        Duration::ZERO
    );
    assert_eq!(
        seek_step_target(Duration::ZERO, None, false),
        Duration::ZERO
    );
}

fn duration_label(duration: Duration) -> SharedString {
    let seconds = duration.as_secs();
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
        .into()
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60).into()
    }
}

#[cfg(test)]
#[test]
fn duration_labels_show_hours_only_when_needed() {
    for (millis, expected) in [
        (0, "0:00"),
        (125_999, "2:05"),
        (3_600_000, "1:00:00"),
        (36_065_000, "10:01:05"),
    ] {
        assert_eq!(
            duration_label(Duration::from_millis(millis)).as_str(),
            expected
        );
    }
}

fn neighbor(index: usize, delta: i32, len: usize) -> Option<usize> {
    index
        .checked_add_signed(delta as isize)
        .filter(|&i| i < len)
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
                if let Err(err) = player.load(next) {
                    player.stop();
                    player.status(format!("{err:#}"));
                }
            } else {
                player.stop();
            }
        },
    );
}

fn start(state: &Controller, index: usize) {
    {
        let mut player = state.borrow_mut();
        player.previous_timer.stop();
        player.status("");
        if let Err(err) = player.load(index) {
            player.status(format!("{err:#}"));
        }
    }
    sync_playback(state);
}

fn play(state: &Controller) {
    let player = state.borrow();
    if player.audio.sink.is_some() && player.selected == player.current {
        drop(player);
        set_playing(state, true);
    } else if let Some(index) = player.selected.or(player.current) {
        drop(player);
        start(state, index);
    }
}

fn set_playing(state: &Controller, playing: bool) {
    state.borrow_mut().playing = playing;
    sync_playback(state);
}

fn sync_playback(state: &Controller) {
    let player = state.borrow();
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
        .current
        .or(player.selected)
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

fn seek_key(state: &Controller, forward: bool, pressed: bool) {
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
        player.seek_step(forward);
        player.last_seek_step = Some(Instant::now());
    }
}

fn bind(ui: &PlayerWindow, state: &Controller, picked: mpsc::Sender<Vec<PathBuf>>) {
    macro_rules! callback {
        ($name:ident, |$p:ident $(, $arg:ident)*| $body:expr) => {{
            let $p = Rc::clone(state);
            ui.$name(move |$($arg),*| $body);
        }};
    }
    callback!(on_play, |s| play(&s));
    callback!(on_pause, |s| set_playing(&s, false));
    callback!(on_stop, |s| s.borrow_mut().stop());
    callback!(on_toggle, |s| {
        let should_pause = {
            let player = s.borrow();
            player.selected == player.current && player.playing
        };
        if should_pause {
            set_playing(&s, false);
        } else {
            play(&s);
        }
    });
    callback!(on_next, |s| {
        let next = {
            let p = s.borrow();
            p.current
                .or(p.selected)
                .and_then(|i| neighbor(i, 1, p.tracks.len()))
        };
        if let Some(i) = next {
            start(&s, i);
        }
    });
    callback!(on_previous, |s| previous(&s));
    callback!(on_seek, |s, frac| s.borrow().seek(frac));
    callback!(on_seek_key, |s, forward, pressed| seek_key(
        &s, forward, pressed
    ));
    callback!(on_select, |s, idx| s.borrow_mut().select(idx as usize));
    callback!(on_activate, |s, idx| {
        if (idx as usize) < s.borrow().tracks.len() {
            start(&s, idx as usize);
        }
    });
    callback!(on_move_selection, |s, delta| {
        let mut p = s.borrow_mut();
        if let Some(i) = p.selected.and_then(|i| neighbor(i, delta, p.tracks.len())) {
            p.select(i);
        }
    });
    callback!(on_reorder, |s, delta| s.borrow_mut().reorder(delta));
    callback!(on_remove, |s| s.borrow_mut().remove());
    callback!(on_add, |s| {
        let mut player = s.borrow_mut();
        if player.picker_open {
            return;
        }
        player.picker_open = true;
        let mut dialog = rfd::FileDialog::new()
            .set_title("Add audio to Barflarf")
            .add_filter("Audio files", &["mp3", "flac", "wav", "ogg", "oga", "m4a"])
            .add_filter("All files", &["*"]);
        player
            .ui()
            .window()
            .with_winit_window(|window| dialog = dialog.clone().set_parent(window));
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
    if let Some(cached) = storage::load_analysis(cache, path, stamp) {
        return Ok(cached);
    }
    let file = File::open(path)?;
    ensure!(
        Stamp::from(file.metadata()?) == stamp,
        "Track changed before analysis"
    );
    let ext = path.extension().and_then(|ext| ext.to_str());
    let result = analysis::analyze(Box::new(file), ext, &mut tempfile::tempfile()?)?;
    ensure!(Stamp::read(path)? == stamp, "Track changed during analysis");
    if let Err(err) = storage::save_analysis(cache, path, stamp, &result) {
        eprintln!("Barflarf cache: {err:#}");
    }
    Ok(result)
}

pub fn run() -> Result<()> {
    // Winit 0.30 delivers file-drop events on X11, but not native Wayland.
    let mut event_loop = EventLoop::<SlintEvent>::with_user_event();
    event_loop.with_x11();
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_event_loop_builder(event_loop)
        .select()?;
    let ui = PlayerWindow::new()?;
    crate::bind_waveform(&ui);
    let storage = Storage::new()?;
    for (name, path, contents) in [
        ("config", &storage.config, CONFIG_TEMPLATE.as_bytes()),
        ("playlist", &storage.playlist, &b""[..]),
    ] {
        if let Err(err) = storage::initialize_file(path, contents) {
            ui.set_status(format!("Cannot create {name}: {err}").into());
        }
    }
    let playlist = storage::load_playlist(&storage.playlist);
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
        selected: (!tracks.is_empty()).then_some(0),
        tracks,
        track_durations: HashMap::new(),
        current: None,
        current_stamp: None,
        audio: audio::Audio::default(),
        playing: false,
        seek_keys: [false; 2],
        last_seek_step: None,
        duration: None,
        previous_timer: Timer::default(),
        progress_timer: Timer::default(),
        job_tx,
        pending: HashSet::new(),
        picker_open: false,
    }));
    let (picked, picker_rx) = mpsc::channel();
    bind(&ui, &state, picked);
    ui.on_analysis_ready({
        let state = Rc::clone(&state);
        move || {
            let mut p = state.borrow_mut();
            for (job, result) in result_rx.try_iter() {
                p.pending.remove(&job);
                if let Ok(analysis) = &result {
                    p.set_track_duration(&job.0, analysis.duration);
                }
                if p.current.is_some_and(|i| p.tracks[i] == job.0) && p.current_stamp == Some(job.1)
                {
                    match result {
                        Ok(analysis) => {
                            p.duration = Some(analysis.duration);
                            p.waveform(Some(&analysis));
                            p.progress(
                                p.audio
                                    .sink
                                    .as_ref()
                                    .map_or(Duration::ZERO, |s| s.get_pos()),
                            );
                        }
                        Err(err) => p.status(format!("Analysis unavailable: {err:#}")),
                    }
                }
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
        }
    });
    ui.show()?;
    ui.window().on_winit_window_event({
        let state = Rc::clone(&state);
        move |_, event| {
            if let WindowEvent::DroppedFile(path) = event {
                state.borrow_mut().add(vec![path.clone()]);
                return EventResult::PreventDefault;
            }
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
        p.waveform(None);
        for i in 0..p.tracks.len() {
            p.queue(i);
        }
    }
    let config = state.borrow().storage.config.clone();
    let defaults = (ui.get_canvas(), ui.get_ink(), ui.get_accent());
    let weak = ui.as_weak();
    let apply = move || {
        let settings = Config::parse(&fs::read_to_string(&config).unwrap_or_default());
        let colors = settings.colors;
        let previous = std::mem::replace(&mut state.borrow_mut().config, settings);
        if previous.colors != colors {
            let ui = weak.unwrap();
            let rgb = |value: u32| Color::from_argb_encoded(0xFF00_0000 | value);
            ui.set_canvas(colors.background.map_or(defaults.0, rgb));
            ui.set_ink(colors.text.map_or(defaults.1, rgb));
            ui.set_accent(colors.accent.map_or(defaults.2, rgb));
        }
    };
    apply();
    let config_timer = Timer::default();
    config_timer.start(TimerMode::Repeated, Duration::from_millis(500), apply);
    slint::run_event_loop()?;
    Ok(())
}
