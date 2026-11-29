use std::{
    cell::RefCell,
    fs,
    io::Seek,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel, Weak};

use super::{Platform, Track, save_playlist};
use crate::{
    PlayerWindow, PlaylistRow,
    analysis::{self, Analysis, AnalysisProgress},
    audio::{self, Audio, TrackDecoder},
    storage::{self, Config, Stamp},
};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const PREVIOUS_INTERVAL: Duration = Duration::from_millis(200);
const ANALYSIS_UPDATE_INTERVAL: Duration = Duration::from_millis(300);

type Tracks = Rc<RefCell<Vec<Track>>>;
type Rows = Rc<VecModel<PlaylistRow>>;
type Controller = Rc<RefCell<Player>>;

struct Job {
    token: u64,
    uri: String,
    name: String,
}

struct Prepared {
    data: Analysis,
    source: TrackDecoder,
}

enum WorkerUpdate {
    Progress(AnalysisProgress),
    Finished(Box<Result<Prepared>>),
}

fn prepare(
    platform: &Platform,
    cache: &Path,
    job: &Job,
    progress: &mut impl FnMut(AnalysisProgress) -> Result<()>,
) -> Result<Prepared> {
    let mut file = platform
        .open(&job.uri)
        .context("Cannot open audio document")?;
    let key = job.uri.as_bytes();
    let name = Path::new(&job.name);
    let extension = name.extension().and_then(|ext| ext.to_str());
    // Retry once if the provider updates the file's metadata while opening or reading it.
    for _ in 0..2 {
        file.rewind()
            .context("Audio document does not support seeking")?;
        let stamp = Stamp::from(file.metadata()?);
        let (data, cache_miss) = match storage::load_analysis(cache, key, stamp) {
            Some(data) => (data, false),
            None => {
                // Cloned descriptors share an offset; analysis finishes before playback.
                let mut scratch = tempfile::tempfile_in(cache)?;
                let data = analysis::analyze_with_progress(
                    Box::new(file.try_clone()?),
                    extension,
                    &mut scratch,
                    &mut *progress,
                )
                .context("Cannot analyze audio document")?;
                (data, true)
            }
        };
        if Stamp::from(file.metadata()?) != stamp {
            continue;
        }
        if cache_miss && let Err(error) = storage::save_analysis(cache, key, stamp, &data) {
            eprintln!("Barflarf: could not cache analysis: {error:#}");
        }
        file.rewind()?;
        let source = audio::decode(file, name).context("Cannot decode audio document")?;
        return Ok(Prepared { data, source });
    }
    anyhow::bail!("Track changed during analysis; try again")
}

struct Player {
    ui: Weak<PlayerWindow>,
    tracks: Tracks,
    rows: Rows,
    playlist: PathBuf,
    config: PathBuf,
    jobs: mpsc::Sender<Job>,
    active_job: Arc<AtomicU64>,
    next_token: u64,
    pending: Option<(usize, u64)>,
    current: Option<usize>,
    duration: Duration,
    audio: Audio,
    playing: bool,
    progress_timer: Timer,
    previous_timer: Timer,
}

impl Player {
    fn status(&self, message: impl Into<slint::SharedString>) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_status(message.into());
        }
    }

    fn selected(&self) -> Option<usize> {
        let index = usize::try_from(self.ui.upgrade()?.get_selected()).ok()?;
        (index < self.tracks.borrow().len()).then_some(index)
    }

    fn select(&self, index: Option<usize>) {
        if let Some(ui) = self.ui.upgrade() {
            let index = index.filter(|&index| index < self.tracks.borrow().len());
            ui.set_selected(index.map_or(-1, |index| index as i32));
        }
    }

    fn cancel_preparation(&mut self) {
        self.active_job.store(0, Ordering::Relaxed);
        if self.pending.take().is_some() {
            self.status("");
        }
    }

    fn stop(&mut self) {
        self.cancel_preparation();
        self.playing = false;
        self.previous_timer.stop();
        self.progress_timer.stop();
        self.audio.stop();
        self.progress(Duration::ZERO);
    }

    fn clear_current(&mut self) {
        self.current = None;
        self.duration = Duration::ZERO;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_current(-1);
            ui.set_rms_levels(ModelRc::default());
        }
    }

    fn request(&mut self, index: usize) {
        let Some((uri, name)) = self
            .tracks
            .borrow()
            .get(index)
            .map(|track| (track.document.uri.clone(), track.name.clone()))
        else {
            return;
        };
        self.stop();
        self.clear_current();
        self.select(Some(index));
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = self.next_token;
        self.active_job.store(token, Ordering::Relaxed);
        if self.jobs.send(Job { token, uri, name }).is_ok() {
            self.pending = Some((index, token));
            self.status("Opening audio…");
        } else {
            self.active_job.store(0, Ordering::Relaxed);
            self.status("Audio worker is unavailable");
        }
    }

    fn report_analysis(&self, token: u64, progress: AnalysisProgress) {
        if !self.pending.is_some_and(|(_, pending)| pending == token) {
            return;
        }
        match progress {
            AnalysisProgress::Decoding(chosen) => {
                let seconds = chosen.as_secs();
                self.status(format!(
                    "Analyzing audio… {}:{:02} decoded",
                    seconds / 60,
                    seconds % 60
                ));
            }
            AnalysisProgress::Waveform => self.status("Building waveform…"),
        }
    }

    fn accept(&mut self, token: u64, result: Result<Prepared>) -> Result<()> {
        let Some((index, _)) = self.pending.filter(|&(_, pending)| pending == token) else {
            return Ok(());
        };
        self.pending = None;
        self.active_job.store(0, Ordering::Relaxed);
        let Prepared { data, source } = result?;
        let config = fs::read_to_string(&self.config)
            .map_or_else(|_| Config::default(), |text| Config::parse(&text));
        let gain = audio::playback_gain(&data, config.target_lufs)?;
        self.audio
            .start(source, gain, false)
            .context("Cannot start audio output")?;
        self.current = Some(index);
        self.duration = data.duration;
        self.playing = true;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_current(index as i32);
            ui.set_rms_levels(ModelRc::new(VecModel::from(
                data.waveform
                    .map(|[rms, _]| analysis::decode_waveform_level(rms))
                    .to_vec(),
            )));
        }
        if let Some(mut row) = self.rows.row_data(index) {
            let seconds = data.duration.as_secs();
            row.duration = if seconds >= 3600 {
                format!(
                    "{}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                )
            } else {
                format!("{}:{:02}", seconds / 60, seconds % 60)
            }
            .into();
            self.rows.set_row_data(index, row);
        }
        self.status("");
        Ok(())
    }

    fn progress(&self, pos: Duration) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_progress(if self.duration.is_zero() {
            0.0
        } else {
            (pos.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0)
        });
        ui.set_elapsed_seconds(pos.as_secs().min(i32::MAX as u64) as i32);
    }

    fn seek_to(&self, pos: Duration) {
        if let Some(sink) = &self.audio.sink {
            match sink.try_seek(pos) {
                Ok(()) => self.progress(pos),
                Err(error) => self.status(format!("Seek failed: {error}")),
            }
        }
    }

    fn play(&mut self) {
        let index = self.selected().or(self.current).unwrap_or(0);
        self.play_track(index);
    }

    fn play_track(&mut self, index: usize) {
        self.previous_timer.stop();
        if self.pending.is_some_and(|(pending, _)| pending == index) {
            self.select(Some(index));
            return;
        }
        if self.current == Some(index)
            && let Some(sink) = &self.audio.sink
        {
            self.select(Some(index));
            sink.play();
            self.playing = true;
        } else {
            self.request(index);
        }
    }

    fn pause(&mut self) {
        self.previous_timer.stop();
        self.cancel_preparation();
        if let Some(sink) = &self.audio.sink {
            sink.pause();
        }
        self.playing = false;
        self.progress_timer.stop();
    }

    fn tick(&mut self) {
        let Some(sink) = &self.audio.sink else { return };
        if !self.playing {
            return;
        }
        if sink.empty() {
            self.advance(true);
        } else {
            self.progress(sink.get_pos());
        }
    }

    fn neighbor(&self, delta: isize) -> Option<usize> {
        self.pending
            .map(|(index, _)| index)
            .or(self.current)
            .or_else(|| self.selected())?
            .checked_add_signed(delta)
            .filter(|&index| index < self.tracks.borrow().len())
    }

    fn advance(&mut self, ended: bool) {
        if let Some(index) = self.neighbor(1) {
            self.request(index);
        } else if ended {
            self.stop();
        }
    }

    fn finish_previous(&mut self, force_previous: bool) {
        self.previous_timer.stop();
        let index = self.neighbor(-1);
        if let Some(sink) = &self.audio.sink {
            if (force_previous || sink.get_pos() < Duration::from_secs(1))
                && let Some(index) = index
            {
                self.request(index);
            } else {
                self.seek_to(Duration::ZERO);
                if self.playing {
                    sink.play();
                }
            }
        } else if let Some(index) = index {
            self.request(index);
        }
    }

    fn remove(&mut self, index: usize) {
        if index >= self.tracks.borrow().len() {
            return;
        }
        let selected = self.selected();
        if self.current == Some(index) {
            self.stop();
            self.clear_current();
        } else if self.pending.is_some_and(|(pending, _)| pending == index) {
            self.stop();
        }
        let shifted = |i| if i > index { i - 1 } else { i };
        self.current = self.current.map(shifted);
        self.pending = self.pending.map(|(i, token)| (shifted(i), token));
        let mut tracks = self.tracks.borrow_mut();
        tracks.remove(index);
        self.rows.remove(index);
        let next = selected.and_then(|selected| {
            if selected == index {
                tracks.len().checked_sub(1).map(|last| last.min(index))
            } else {
                Some(shifted(selected))
            }
        });
        if let Err(error) = save_playlist(&self.playlist, &tracks) {
            self.status(format!("Could not save playlist: {error}"));
        }
        drop(tracks);
        self.select(next);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_current(self.current.map_or(-1, |i| i as i32));
        }
    }
}

fn watch(controller: &Controller) {
    let state = controller.borrow();
    if !state.playing || state.progress_timer.running() {
        return;
    }
    let weak = Rc::downgrade(controller);
    state
        .progress_timer
        .start(TimerMode::Repeated, PROGRESS_INTERVAL, move || {
            if let Some(state) = weak.upgrade() {
                state.borrow_mut().tick();
            }
        });
}

pub(super) fn bind(
    ui: &PlayerWindow,
    platform: Platform,
    tracks: Tracks,
    rows: Rows,
    playlist: PathBuf,
    config: PathBuf,
    cache: PathBuf,
) -> Result<()> {
    fs::create_dir_all(&cache)?;
    let (jobs, work) = mpsc::channel::<Job>();
    let (results, done) = mpsc::channel();
    let active_job = Arc::new(AtomicU64::new(0));
    let worker_job = active_job.clone();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        for job in work {
            let active = || worker_job.load(Ordering::Relaxed) == job.token;
            if !active() {
                continue;
            }
            let notify = |update| -> Result<()> {
                results.send((job.token, update))?;
                weak.upgrade_in_event_loop(|ui| ui.invoke_analysis_ready())?;
                Ok(())
            };
            let mut last_update = None;
            let result = prepare(&platform, &cache, &job, &mut |progress| {
                ensure!(active(), "Audio preparation canceled");
                let now = Instant::now();
                if last_update.is_none_or(|last| now - last >= ANALYSIS_UPDATE_INTERVAL) {
                    last_update = Some(now);
                    notify(WorkerUpdate::Progress(progress))?;
                }
                Ok(())
            });
            if active() && notify(WorkerUpdate::Finished(Box::new(result))).is_err() {
                break;
            }
        }
    });
    let player = Rc::new(RefCell::new(Player {
        ui: ui.as_weak(),
        tracks,
        rows,
        playlist,
        config,
        jobs,
        active_job,
        next_token: 0,
        pending: None,
        current: None,
        duration: Duration::ZERO,
        audio: Audio::default(),
        playing: false,
        progress_timer: Timer::default(),
        previous_timer: Timer::default(),
    }));
    ui.on_analysis_ready({
        let player = player.clone();
        move || {
            while let Ok((token, update)) = done.try_recv() {
                let mut state = player.borrow_mut();
                match update {
                    WorkerUpdate::Progress(progress) => state.report_analysis(token, progress),
                    WorkerUpdate::Finished(data) => {
                        if let Err(error) = state.accept(token, *data) {
                            state.status(error.to_string());
                            eprintln!("Barflarf: {error:#}");
                        }
                    }
                }
            }
            watch(&player);
        }
    });
    ui.on_select({
        let player = player.clone();
        move |i| player.borrow().select(usize::try_from(i).ok())
    });
    ui.on_activate({
        let player = player.clone();
        move |i| {
            if let Ok(i) = usize::try_from(i) {
                player.borrow_mut().play_track(i);
                watch(&player);
            }
        }
    });
    ui.on_play({
        let player = player.clone();
        move || {
            player.borrow_mut().play();
            watch(&player);
        }
    });
    ui.on_pause({
        let player = player.clone();
        move || player.borrow_mut().pause()
    });
    ui.on_stop({
        let player = player.clone();
        move || player.borrow_mut().stop()
    });
    ui.on_toggle({
        let player = player.clone();
        move || {
            let mut state = player.borrow_mut();
            let requested = state.pending.map(|(i, _)| i).or(state.current);
            if (state.playing || state.pending.is_some())
                && state.selected().or(state.current) == requested
            {
                state.pause();
            } else {
                state.play();
            }
            drop(state);
            watch(&player);
        }
    });
    ui.on_next({
        let player = player.clone();
        move || player.borrow_mut().advance(false)
    });
    ui.on_previous({
        let player = player.clone();
        move || {
            let mut state = player.borrow_mut();
            if state.previous_timer.running() {
                state.finish_previous(true);
            } else if let Some(sink) = &state.audio.sink {
                sink.pause();
                let weak = Rc::downgrade(&player);
                state
                    .previous_timer
                    .start(TimerMode::SingleShot, PREVIOUS_INTERVAL, move || {
                        if let Some(player) = weak.upgrade() {
                            player.borrow_mut().finish_previous(false);
                        }
                    });
            } else {
                state.finish_previous(false);
            }
        }
    });
    ui.on_seek({
        let player = player.clone();
        move |fraction| {
            if fraction.is_finite() {
                let state = player.borrow();
                state.seek_to(state.duration.mul_f32(fraction.clamp(0.0, 1.0)));
            }
        }
    });
    ui.on_remove_track({
        let player = player.clone();
        move |index| {
            if let Ok(index) = usize::try_from(index) {
                player.borrow_mut().remove(index);
            }
        }
    });
    ui.on_remove(move || {
        let mut state = player.borrow_mut();
        if let Some(index) = state.selected() {
            state.remove(index);
        }
    });
    Ok(())
}
