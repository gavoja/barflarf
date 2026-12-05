use std::{
    fs,
    io::{Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use jni::jni_str;
use rodio::Source;

use super::{Document, Platform, Track, load_playlist, save_playlist};
use crate::{
    analysis::{self, Analysis, AnalysisProgress},
    audio::{self, Audio, TrackDecoder},
    storage::{self, Config, Stamp},
};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const OUTPUT_STALL_TIMEOUT: Duration = Duration::from_secs(2);
const PREVIOUS_INTERVAL: Duration = Duration::from_millis(200);
const ANALYSIS_UPDATE_INTERVAL: Duration = Duration::from_millis(300);
const DUCK_VOLUME: f32 = 0.2;

// android.media.session.PlaybackState values.
const STATE_STOPPED: i32 = 1;
const STATE_PAUSED: i32 = 2;
const STATE_PLAYING: i32 = 3;
const STATE_BUFFERING: i32 = 6;
const STATE_ERROR: i32 = 7;

pub(super) enum Command {
    Play(Option<u64>),
    Search(String),
    Toggle(Option<u64>),
    Pause,
    SetDucked(bool),
    Stop,
    Next,
    Previous,
    Seek(Duration),
    Add(Vec<Document>),
    Open(Document),
    Remove(u64),
    /// Moves a playlist entry to the given index, clamped to the playlist.
    Move(u64, usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DocumentAction {
    Restore,
    Add,
    Open,
}

enum Event {
    Command(Command),
    Documents(Vec<(Document, String)>, DocumentAction, bool),
    Progress(u64, AnalysisProgress),
    Prepared(u64, Box<Result<Prepared>>),
    OutputError(u64, rodio::cpal::StreamError),
    Shutdown,
}

#[derive(Clone, Default)]
pub(super) struct Snapshot {
    pub tracks: Arc<Vec<Track>>,
    pub current: Option<u64>,
    pub pending: Option<u64>,
    /// Playback is active or waiting to start.
    pub playing: bool,
    pub position: Duration,
    pub waveform: Arc<Vec<f32>>,
    pub status: String,
}

impl Snapshot {
    pub fn track(&self, id: u64) -> Option<&Track> {
        self.tracks.iter().find(|track| track.id == id)
    }
}

pub(super) struct Engine {
    events: mpsc::Sender<Event>,
    snapshot: Arc<Mutex<Arc<Snapshot>>>,
}

impl Engine {
    pub fn start(platform: Platform) -> Result<Self> {
        let files = platform.directory(jni_str!("filesPath"))?;
        let playlist = files.join("playlist.m3u8");
        let config = files.join("config.toml");
        let cache = platform.directory(jni_str!("cachePath"))?.join("analysis");
        storage::initialize_file(&playlist, b"")?;
        storage::initialize_file(&config, storage::CONFIG_TEMPLATE.as_bytes())?;
        fs::create_dir_all(&cache)?;

        let (events, inbox) = mpsc::channel();
        let (jobs, work) = mpsc::channel();
        let (documents, scan) = mpsc::channel();
        let active = Arc::new(AtomicU64::new(0));
        let snapshot: Arc<Mutex<Arc<Snapshot>>> = Arc::default();
        let analysis = AnalysisWorker {
            platform: platform.clone(),
            cache,
            active: active.clone(),
            events: events.clone(),
        };
        std::thread::spawn(move || analysis.run(work));
        let results = events.clone();
        let resolver = platform.clone();
        std::thread::spawn(move || scan_documents(&resolver, scan, results));
        let mut state = Snapshot::default();
        let restoring = match load_playlist(&playlist) {
            Ok(restored) => {
                documents.send((restored, DocumentAction::Restore))?;
                true
            }
            Err(_) => {
                state.status = "Could not read the playlist".into();
                false
            }
        };
        let shared = snapshot.clone();
        let output_events = events.clone();
        std::thread::spawn(move || {
            Player {
                state,
                platform,
                playlist,
                config,
                documents,
                jobs,
                active,
                token: 0,
                // A stale browser ID must not select a different row after service restart.
                last_id: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos() as u64
                    & (i64::MAX as u64 >> 1),
                duration: Duration::ZERO,
                gain: None,
                ducked: false,
                output_start: Duration::ZERO,
                last_progress: (Instant::now(), Duration::ZERO),
                output_events,
                pending: None,
                foreground: false,
                playing: false,
                failed: false,
                previous: None,
                restoring,
                deferred: None,
                audio: Audio::default(),
            }
            .run(inbox, &shared);
        });
        Ok(Self { events, snapshot })
    }

    pub fn send(&self, command: Command) -> bool {
        self.events.send(Event::Command(command)).is_ok()
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshot.lock().unwrap().clone()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Shutdown);
    }
}

fn scan_documents(
    platform: &Platform,
    scan: mpsc::Receiver<(Vec<Document>, DocumentAction)>,
    events: mpsc::Sender<Event>,
) {
    for (documents, action) in scan {
        let mut tracks = Vec::new();
        let mut errors = false;
        for document in documents {
            let name = platform
                .name(&document.uri)
                .ok()
                .flatten()
                .unwrap_or_else(|| "Audio document".into());
            let probe = (|| -> Result<()> {
                let mut file = platform.open(&document.uri)?;
                ensure!(file.seek(SeekFrom::End(0))? > 0, "Empty document");
                file.rewind()?;
                Ok(())
            })();
            if probe.is_err() {
                errors = true;
                if action != DocumentAction::Restore {
                    continue;
                }
            }
            tracks.push((document, name));
        }
        if events
            .send(Event::Documents(tracks, action, errors))
            .is_err()
        {
            break;
        }
    }
}

struct Job {
    token: u64,
    track: Track,
    seek: Option<Duration>,
}

struct Prepared {
    data: Option<Analysis>,
    source: TrackDecoder,
}

struct AnalysisWorker {
    platform: Platform,
    cache: PathBuf,
    active: Arc<AtomicU64>,
    events: mpsc::Sender<Event>,
}

impl AnalysisWorker {
    fn run(self, work: mpsc::Receiver<Job>) {
        for job in work {
            let active = || self.active.load(Ordering::Relaxed) == job.token;
            if !active() {
                continue;
            }
            let mut last_update = None;
            let result = if let Some(position) = job.seek {
                self.prepare_seek(&job.track, position)
            } else {
                self.prepare(&job.track, &mut |progress| {
                    ensure!(active(), "Audio preparation canceled");
                    let now = Instant::now();
                    if last_update.is_none_or(|last| now - last >= ANALYSIS_UPDATE_INTERVAL) {
                        last_update = Some(now);
                        self.events.send(Event::Progress(job.token, progress))?;
                    }
                    Ok(())
                })
            };
            if active()
                && self
                    .events
                    .send(Event::Prepared(job.token, Box::new(result)))
                    .is_err()
            {
                break;
            }
        }
    }

    fn prepare_seek(&self, track: &Track, position: Duration) -> Result<Prepared> {
        let file = self.platform.open(&track.document.uri)?;
        let mut source = audio::decode(file, Path::new(&track.name))?;
        if !position.is_zero() {
            source
                .try_seek(position)
                .map_err(|error| anyhow::anyhow!("Cannot seek audio document: {error}"))?;
        }
        Ok(Prepared { data: None, source })
    }

    fn prepare(
        &self,
        track: &Track,
        progress: &mut impl FnMut(AnalysisProgress) -> Result<()>,
    ) -> Result<Prepared> {
        let mut file = self
            .platform
            .open(&track.document.uri)
            .context("Cannot open audio document")?;
        let key = track.document.uri.as_bytes();
        let name = Path::new(&track.name);
        let extension = name.extension().and_then(|ext| ext.to_str());
        // Retry once if the provider updates the file's metadata while opening or reading it.
        for _ in 0..2 {
            file.rewind()
                .context("Audio document does not support seeking")?;
            let stamp = Stamp::from(file.metadata()?);
            let (data, cache_miss) = match storage::load_analysis(&self.cache, key, stamp) {
                Some(data) => (data, false),
                None => {
                    // Cloned descriptors share an offset; analysis finishes before playback.
                    let mut scratch = tempfile::tempfile_in(&self.cache)?;
                    let data = analysis::analyze(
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
            if cache_miss && let Err(error) = storage::save_analysis(&self.cache, key, stamp, &data)
            {
                eprintln!("Barflarf: could not cache analysis: {error:#}");
            }
            file.rewind()?;
            let source = audio::decode(file, name).context("Cannot decode audio document")?;
            return Ok(Prepared {
                data: Some(data),
                source,
            });
        }
        anyhow::bail!("Track changed during analysis; try again")
    }
}

struct Player {
    state: Snapshot,
    platform: Platform,
    playlist: PathBuf,
    config: PathBuf,
    documents: mpsc::Sender<(Vec<Document>, DocumentAction)>,
    jobs: mpsc::Sender<Job>,
    active: Arc<AtomicU64>,
    token: u64,
    last_id: u64,
    pending: Option<u64>,
    duration: Duration,
    gain: Option<f32>,
    ducked: bool,
    output_start: Duration,
    last_progress: (Instant, Duration),
    output_events: mpsc::Sender<Event>,
    audio: Audio,
    foreground: bool,
    playing: bool,
    failed: bool,
    previous: Option<Instant>,
    restoring: bool,
    deferred: Option<Command>,
}

impl Player {
    fn run(mut self, inbox: mpsc::Receiver<Event>, shared: &Mutex<Arc<Snapshot>>) {
        self.publish(shared);
        self.publish_session();
        loop {
            let event = if let Some(deadline) = self.previous {
                inbox.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            } else if self.playing && self.audio.sink.is_some() {
                inbox.recv_timeout(PROGRESS_INTERVAL)
            } else {
                inbox
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            };
            let result = match event {
                Ok(Event::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.previous.is_some() {
                        self.finish_previous(false)
                    } else if self.audio.sink.as_ref().is_some_and(|sink| sink.empty()) {
                        self.advance(true)
                    } else {
                        self.update_position();
                        if self.last_progress.0.elapsed() >= OUTPUT_STALL_TIMEOUT {
                            self.output_failed(anyhow::anyhow!(
                                "Audio output stalled; press Play to retry"
                            ));
                            Ok(())
                        } else {
                            self.publish(shared);
                            continue;
                        }
                    }
                }
                Ok(Event::Command(command)) => self.command(command),
                Ok(Event::OutputError(token, error))
                    if token == self.token && self.audio.sink.is_some() =>
                {
                    self.output_failed(
                        anyhow::Error::new(error)
                            .context("Audio output interrupted; press Play to retry"),
                    );
                    Ok(())
                }
                Ok(Event::Prepared(token, result)) if self.pending == Some(token) => {
                    let resuming = self.state.pending.is_none();
                    match self.accept(*result) {
                        Err(error) if resuming => {
                            self.output_failed(error);
                            Ok(())
                        }
                        result => result,
                    }
                }
                Ok(Event::Documents(tracks, action, errors)) => {
                    let added = self.add(tracks, action == DocumentAction::Restore, errors);
                    match action {
                        DocumentAction::Restore => {
                            self.restoring = false;
                            self.deferred
                                .take()
                                .map_or(Ok(()), |command| self.command(command))
                        }
                        DocumentAction::Open => added.map_or(Ok(()), |id| self.play(Some(id))),
                        DocumentAction::Add => Ok(()),
                    }
                }
                Ok(Event::Progress(token, progress)) if self.pending == Some(token) => {
                    self.state.status = match progress {
                        AnalysisProgress::Decoding(chosen) => {
                            let seconds = chosen.as_secs();
                            format!(
                                "Analyzing audio… {}:{:02} decoded",
                                seconds / 60,
                                seconds % 60
                            )
                        }
                        AnalysisProgress::Waveform => "Building waveform…".into(),
                    };
                    self.publish(shared);
                    continue;
                }
                _ => continue,
            };
            if let Err(error) = result {
                self.stop();
                self.error(error);
            }
            self.update_position();
            self.publish(shared);
            self.publish_session();
        }
        self.stop();
    }

    fn publish(&self, shared: &Mutex<Arc<Snapshot>>) {
        *shared.lock().unwrap() = Arc::new(Snapshot {
            playing: self.playing || self.pending.is_some(),
            ..self.state.clone()
        });
    }

    fn publish_session(&self) {
        let track = self.now().and_then(|id| self.state.track(id));
        let state = if self.pending.is_some() {
            STATE_BUFFERING
        } else if self.failed {
            STATE_ERROR
        } else if self.playing {
            STATE_PLAYING
        } else if self.gain.is_some() {
            STATE_PAUSED
        } else {
            STATE_STOPPED
        };
        self.platform.publish_state(
            state,
            track,
            self.state.position,
            self.neighbor(-1).is_some(),
            self.neighbor(1).is_some(),
            self.failed.then_some(self.state.status.as_str()),
        );
    }

    fn now(&self) -> Option<u64> {
        self.state.pending.or(self.state.current)
    }

    fn command(&mut self, command: Command) -> Result<()> {
        if self.restoring {
            match command {
                Command::Search(_) | Command::Play(None) => {
                    self.deferred = Some(command);
                    return Ok(());
                }
                Command::Pause | Command::Stop => self.deferred = None,
                _ => {}
            }
        }
        match command {
            Command::Play(id) => self.play(id),
            Command::Toggle(id) => {
                if (self.playing || self.pending.is_some()) && id.or(self.now()) == self.now() {
                    self.pause();
                    Ok(())
                } else {
                    self.play(id)
                }
            }
            Command::Search(query) => {
                let query = query.trim().to_lowercase();
                if query.is_empty() || query == "barflarf" {
                    self.play(None)
                } else if let Some(id) = self
                    .state
                    .tracks
                    .iter()
                    .find(|track| {
                        track.document.persistent && track.name.to_lowercase().contains(&query)
                    })
                    .map(|track| track.id)
                {
                    self.play(Some(id))
                } else {
                    // A failed search must not interrupt a track that is already playing.
                    self.state.status = "No matching track in the playlist".into();
                    self.failed = !self.playing && self.pending.is_none();
                    Ok(())
                }
            }
            Command::Pause => {
                self.pause();
                Ok(())
            }
            Command::SetDucked(ducked) => {
                if self.foreground {
                    self.ducked = ducked;
                    if let (Some(sink), Some(gain)) = (&self.audio.sink, self.gain) {
                        sink.set_volume(self.output_volume(gain));
                    }
                }
                Ok(())
            }
            Command::Stop => {
                self.stop();
                Ok(())
            }
            Command::Next => self.advance(false),
            Command::Previous => {
                if self.previous.is_some() {
                    self.finish_previous(true)
                } else if self.gain.is_some() {
                    if let Some(sink) = &self.audio.sink {
                        sink.pause();
                    }
                    self.previous = Some(Instant::now() + PREVIOUS_INTERVAL);
                    Ok(())
                } else {
                    self.finish_previous(false)
                }
            }
            Command::Seek(pos) => self.seek(pos),
            Command::Add(documents) => self.scan(documents, DocumentAction::Add),
            Command::Open(document) => self.scan(vec![document], DocumentAction::Open),
            Command::Remove(id) => {
                self.remove(id);
                Ok(())
            }
            Command::Move(id, index) => {
                self.move_track(id, index);
                Ok(())
            }
        }
    }

    fn scan(&mut self, documents: Vec<Document>, action: DocumentAction) -> Result<()> {
        if self.documents.send((documents, action)).is_err() {
            self.state.status = "Document worker is unavailable".into();
        }
        Ok(())
    }

    fn play(&mut self, id: Option<u64>) -> Result<()> {
        let Some(id) = id
            .or(self.now())
            .or_else(|| self.state.tracks.first().map(|track| track.id))
        else {
            return Ok(());
        };
        let Some(track) = self.state.track(id).cloned() else {
            return Ok(());
        };
        let was_going_back = self.previous.take().is_some();
        if self.state.pending == Some(id) {
            return Ok(());
        }
        self.failed = false;
        self.state.status.clear();
        if self.state.current == Some(id) && self.gain.is_some() {
            if let Some(sink) = &self.audio.sink {
                if was_going_back {
                    self.last_progress.0 = Instant::now();
                    sink.play();
                }
                return Ok(());
            }
            if self.pending.is_some() {
                return Ok(());
            }
            if self.state.position >= self.duration {
                return self.advance(true);
            }
            return self
                .begin()
                .and_then(|()| {
                    self.playing = true;
                    self.queue(track, Some(self.state.position))
                })
                .or_else(|error| {
                    self.output_failed(error);
                    Ok(())
                });
        }
        self.begin()?;
        self.reset_output();
        // A reloaded track keeps its waveform until analysis shows whether the levels changed.
        if self.state.current != Some(id) {
            self.state.waveform = Arc::default();
        }
        self.state.current = None;
        self.duration = Duration::ZERO;
        self.queue(track, None)?;
        self.state.pending = Some(id);
        self.state.status = "Opening audio…".into();
        Ok(())
    }

    fn queue(&mut self, track: Track, seek: Option<Duration>) -> Result<()> {
        self.token = self.token.wrapping_add(1).max(1);
        self.active.store(self.token, Ordering::Relaxed);
        self.jobs
            .send(Job {
                token: self.token,
                track,
                seek,
            })
            .context("Audio worker is unavailable")?;
        self.pending = Some(self.token);
        Ok(())
    }

    fn accept(&mut self, result: Result<Prepared>) -> Result<()> {
        let track_id = self.state.pending;
        self.cancel_preparation();
        let Prepared { data, source } = result?;
        let gain = if let Some(data) = &data {
            let config = fs::read_to_string(&self.config)
                .map_or_else(|_| Config::default(), |text| Config::parse(&text));
            analysis::playback_gain(data, config.target_lufs)?
        } else {
            self.gain.expect("reopening a loaded track")
        };
        let token = self.token;
        let events = self.output_events.clone();
        let volume = self.output_volume(gain);
        self.audio
            .start(source, volume, move |error| {
                let _ = events.send(Event::OutputError(token, error));
            })
            .context("Cannot start audio output")?;
        if let Some(data) = data {
            self.state.current = track_id;
            self.duration = data.duration;
            if let Some(track) = Arc::make_mut(&mut self.state.tracks)
                .iter_mut()
                .find(|track| Some(track.id) == track_id)
            {
                track.duration = data.duration;
            }
            let levels = data.levels();
            if *self.state.waveform != levels {
                self.state.waveform = Arc::new(levels);
            }
        }
        self.gain = Some(gain);
        self.output_start = self.state.position;
        self.last_progress = (Instant::now(), Duration::ZERO);
        self.playing = true;
        Ok(())
    }

    fn output_volume(&self, gain: f32) -> f32 {
        if self.ducked {
            gain * DUCK_VOLUME
        } else {
            gain
        }
    }

    fn begin(&mut self) -> Result<()> {
        if !self.foreground {
            self.platform.begin_playback()?;
            self.foreground = true;
        }
        Ok(())
    }

    fn end(&mut self) {
        self.ducked = false;
        if self.foreground {
            self.foreground = false;
            self.platform.end_playback();
        }
    }

    fn cancel_preparation(&mut self) {
        self.active.store(0, Ordering::Relaxed);
        self.state.pending = None;
        if self.pending.take().is_some() {
            self.state.status.clear();
        }
    }

    fn reset_output(&mut self) {
        self.cancel_preparation();
        self.previous = None;
        self.playing = false;
        self.audio.stop();
        self.gain = None;
        self.state.position = Duration::ZERO;
    }

    fn stop(&mut self) {
        self.reset_output();
        self.failed = false;
        self.state.status.clear();
        self.end();
    }

    fn pause(&mut self) {
        self.update_position();
        self.cancel_preparation();
        self.previous = None;
        self.playing = false;
        // Never resume an AAudio stream left behind by a focus or route change.
        self.audio.stop();
        self.end();
    }

    fn output_failed(&mut self, error: anyhow::Error) {
        self.pause();
        self.error(error);
    }

    fn error(&mut self, error: anyhow::Error) {
        eprintln!("Barflarf: {error:#}");
        self.failed = true;
        self.state.status = error.to_string();
        if self.state.current.is_none() {
            // Drop a waveform kept on screen while its track was reloading.
            self.state.waveform = Arc::default();
        }
    }

    fn update_position(&mut self) {
        if let Some(sink) = &self.audio.sink {
            let elapsed = sink.get_pos();
            if elapsed != self.last_progress.1 {
                self.last_progress = (Instant::now(), elapsed);
            }
            self.state.position = (self.output_start + elapsed).min(self.duration);
        }
    }

    fn seek(&mut self, pos: Duration) -> Result<()> {
        if self.gain.is_none() {
            return Ok(());
        }
        self.previous = None;
        self.cancel_preparation();
        self.audio.stop();
        self.state.position = pos.min(self.duration);
        if self.playing {
            if self.state.position >= self.duration {
                return self.advance(true);
            }
            let track = self
                .state
                .current
                .and_then(|id| self.state.track(id))
                .expect("seeking a loaded track")
                .clone();
            // Sink::try_seek waits on the output callback, which may have stopped.
            // Seek the decoder on the worker before handing it to a fresh stream.
            self.queue(track, Some(self.state.position))?;
        }
        Ok(())
    }

    fn neighbor(&self, delta: isize) -> Option<u64> {
        let id = self.now()?;
        let index = self.state.tracks.iter().position(|track| track.id == id)?;
        self.state
            .tracks
            .get(index.checked_add_signed(delta)?)
            .map(|track| track.id)
    }

    fn advance(&mut self, ended: bool) -> Result<()> {
        if let Some(id) = self.neighbor(1) {
            self.play(Some(id))?;
        } else if ended {
            self.stop();
        }
        Ok(())
    }

    fn finish_previous(&mut self, force_previous: bool) -> Result<()> {
        self.previous = None;
        if let Some(id) = self.neighbor(-1)
            && (force_previous || self.state.position < Duration::from_secs(1))
        {
            return self.play(Some(id));
        }
        self.seek(Duration::ZERO)
    }

    fn add(
        &mut self,
        documents: Vec<(Document, String)>,
        restoring: bool,
        errors: bool,
    ) -> Option<u64> {
        let temporary = documents.iter().any(|(doc, _)| !doc.persistent);
        let changed = !documents.is_empty();
        let tracks = Arc::make_mut(&mut self.state.tracks);
        let first = tracks.len();
        for (document, name) in documents {
            self.last_id += 1;
            tracks.push(Track {
                id: self.last_id,
                document,
                name,
                duration: Duration::ZERO,
            });
        }
        self.state.status =
            if !restoring && changed && save_playlist(&self.playlist, tracks).is_err() {
                "Could not save the playlist"
            } else if errors {
                "Some files cannot be opened or do not support seeking"
            } else if temporary {
                "Some documents are available for this session only"
            } else if tracks.is_empty() {
                "Tap + to add audio"
            } else {
                ""
            }
            .into();
        if changed {
            self.platform.publish_catalog(tracks);
        }
        tracks.get(first).map(|track| track.id)
    }

    fn remove(&mut self, id: u64) {
        let Some(index) = self.state.tracks.iter().position(|track| track.id == id) else {
            return;
        };
        if self.now() == Some(id) {
            self.stop();
            self.state.current = None;
            self.state.waveform = Arc::default();
            self.duration = Duration::ZERO;
        }
        let tracks = Arc::make_mut(&mut self.state.tracks);
        tracks.remove(index);
        if let Err(error) = save_playlist(&self.playlist, tracks) {
            self.state.status = format!("Could not save playlist: {error}");
        }
        self.platform.publish_catalog(tracks);
    }

    fn move_track(&mut self, id: u64, index: usize) {
        let Some(from) = self.state.tracks.iter().position(|track| track.id == id) else {
            return;
        };
        let to = index.min(self.state.tracks.len() - 1);
        if from == to {
            return;
        }
        // Tracks are addressed by ID, so reordering never interrupts playback.
        let tracks = Arc::make_mut(&mut self.state.tracks);
        let track = tracks.remove(from);
        tracks.insert(to, track);
        if let Err(error) = save_playlist(&self.playlist, tracks) {
            self.state.status = format!("Could not save playlist: {error}");
        }
        self.platform.publish_catalog(tracks);
    }
}
