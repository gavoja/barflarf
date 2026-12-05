use std::{
    cell::RefCell, collections::HashMap, path::PathBuf, rc::Weak, sync::mpsc, time::Duration,
};

use futures_channel::oneshot;
use slint::{
    ComponentHandle,
    winit_031::{WinitWindowAccessor, winit::window::UserAttentionType},
};
use url::Url;
use zbus::{
    blocking::{Connection, connection::Builder},
    fdo,
    zvariant::{ObjectPath, Value},
};

use super::{
    Controller, Player, load_track, next_index, open_files, previous_index, set_playing, start,
};

const NAME: &str = "org.mpris.MediaPlayer2.barflarf";
const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const LAUNCHER: &str = "org.barflarf.Launcher";
const MIME_TYPES: &str = "audio/mpeg;audio/flac;audio/x-flac;audio/wav;audio/x-wav;audio/vnd.wave;audio/ogg;audio/x-vorbis+ogg;application/ogg;audio/mp4;audio/x-m4a";

type Metadata = HashMap<&'static str, Value<'static>>;

thread_local! {
    static CONTROLLER: RefCell<Weak<RefCell<Player>>> = const { RefCell::new(Weak::new()) };
}

// D-Bus dispatch runs off the UI thread; all transport and playlist state belongs to Slint.
async fn on_ui<T: Send + 'static>(
    f: impl FnOnce(&Controller) -> T + Send + 'static,
) -> fdo::Result<T> {
    let (tx, rx) = oneshot::channel();
    let gone = || fdo::Error::Failed("Barflarf window is unavailable".into());
    slint::invoke_from_event_loop(move || {
        if let Some(state) = CONTROLLER.with(|controller| controller.borrow().upgrade()) {
            let _ = tx.send(f(&state));
        }
    })
    .map_err(|_| gone())?;
    rx.await.map_err(|_| gone())
}

fn raise(state: &Controller) {
    let _ = state.borrow().ui().window().with_winit_window(|window| {
        window.focus_window();
        // Wayland leaves focus decisions to the compositor.
        window.request_user_attention(Some(UserAttentionType::Informational));
    });
}

struct Root;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    async fn raise(&self) -> fdo::Result<()> {
        on_ui(raise).await
    }

    async fn quit(&self) -> fdo::Result<()> {
        slint::quit_event_loop().map_err(|err| fdo::Error::Failed(err.to_string()))
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn identity(&self) -> &str {
        "Barflarf"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn desktop_entry(&self) -> &str {
        "barflarf"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_uri_schemes(&self) -> Vec<&str> {
        vec!["file"]
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_mime_types(&self) -> Vec<&str> {
        MIME_TYPES.split(';').collect()
    }
}

struct Launcher;

#[zbus::interface(name = "org.barflarf.Launcher")]
impl Launcher {
    async fn open_files(&self, uris: Vec<String>) -> fdo::Result<()> {
        let paths = uris
            .into_iter()
            .map(|uri| local_path(&uri))
            .collect::<fdo::Result<_>>()?;
        on_ui(move |state| {
            open_files(state, paths);
            raise(state);
        })
        .await
    }
}

fn local_path(uri: &str) -> fdo::Result<PathBuf> {
    Url::parse(uri)
        .ok()
        .filter(|url| url.scheme() == "file")
        .and_then(|url| url.to_file_path().ok())
        .filter(|path| path.is_file())
        .ok_or_else(|| fdo::Error::InvalidArgs("Expected a local file URI".into()))
}

fn set_remote_playing(state: &Controller, playing: bool) {
    let mut p = state.borrow_mut();
    if let Some(pending) = &mut p.pending_start {
        pending.playing = playing;
        p.publish_playing();
    } else if p.audio.sink.is_some() {
        drop(p);
        set_playing(state, playing);
    } else if playing && let Some(index) = p.current.or(p.selected_track()) {
        drop(p);
        start(state, index);
    }
}

fn skip(state: &Controller, index: usize) {
    let mut p = state.borrow_mut();
    if p.audio.sink.is_none() && p.pending_start.is_none() {
        p.clear_current();
        p.select(index);
        p.publish_media();
    } else {
        let playing = p.pending_start.map_or(p.playing, |pending| pending.playing);
        drop(p);
        load_track(state, index, playing);
    }
}

fn stop(state: &Controller) {
    let mut p = state.borrow_mut();
    p.stop();
    p.publish_media();
}

struct Transport;

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Transport {
    async fn next(&self) -> fdo::Result<()> {
        on_ui(|state| {
            let next = next_index(&state.borrow());
            if let Some(next) = next {
                skip(state, next);
            }
        })
        .await
    }

    async fn previous(&self) -> fdo::Result<()> {
        on_ui(|state| {
            let previous = previous_index(&state.borrow());
            if let Some(previous) = previous {
                skip(state, previous);
            }
        })
        .await
    }

    async fn pause(&self) -> fdo::Result<()> {
        on_ui(|state| set_remote_playing(state, false)).await
    }

    async fn play_pause(&self) -> fdo::Result<()> {
        on_ui(|state| {
            let active = {
                let p = state.borrow();
                if !p.can_play() {
                    return Err(fdo::Error::Failed("No track to play".into()));
                }
                p.pending_start.map_or(p.playing, |pending| pending.playing)
            };
            set_remote_playing(state, !active);
            Ok(())
        })
        .await?
    }

    async fn stop(&self) -> fdo::Result<()> {
        on_ui(stop).await
    }

    async fn play(&self) -> fdo::Result<()> {
        on_ui(|state| set_remote_playing(state, true)).await
    }

    async fn seek(&self, offset: i64) -> fdo::Result<()> {
        on_ui(move |state| {
            let p = state.borrow();
            if !p.can_seek() {
                return;
            }
            let target = p.position().saturating_add(offset).max(0);
            if p.duration.is_some_and(|len| target > micros(len)) {
                let next = next_index(&p);
                drop(p);
                if let Some(next) = next {
                    skip(state, next);
                } else {
                    stop(state);
                }
            } else {
                p.seek_to(Duration::from_micros(target as u64));
            }
        })
        .await
    }

    async fn set_position(&self, track_id: ObjectPath<'_>, position: i64) -> fdo::Result<()> {
        let track_id = track_id.into_owned();
        on_ui(move |state| {
            let p = state.borrow();
            if p.can_seek()
                && track_id == p.track_id()
                && p.duration
                    .is_some_and(|len| (0..=micros(len)).contains(&position))
            {
                p.seek_to(Duration::from_micros(position as u64));
            }
        })
        .await
    }

    #[zbus(name = "OpenUri")]
    async fn open_uri(&self, uri: &str) -> fdo::Result<()> {
        let path = local_path(uri)?;
        on_ui(move |state| open_files(state, vec![path])).await
    }

    #[zbus(property)]
    async fn playback_status(&self) -> fdo::Result<&'static str> {
        on_ui(|state| state.borrow().playback_status()).await
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    async fn set_rate(&self, rate: f64) -> fdo::Result<()> {
        match rate {
            0.0 => self.pause().await,
            1.0 => Ok(()),
            _ => Err(fdo::Error::InvalidArgs(
                "Only normal playback speed is supported".into(),
            )),
        }
    }

    #[zbus(property)]
    async fn metadata(&self) -> fdo::Result<Metadata> {
        on_ui(|state| state.borrow().metadata()).await
    }

    #[zbus(property)]
    async fn volume(&self) -> fdo::Result<f64> {
        on_ui(|state| state.borrow().volume).await
    }

    #[zbus(property)]
    async fn set_volume(&self, volume: f64) -> fdo::Result<()> {
        if !volume.is_finite() {
            return Err(fdo::Error::InvalidArgs("Expected a finite volume".into()));
        }
        on_ui(move |state| {
            let mut p = state.borrow_mut();
            p.volume = volume.clamp(0.0, 1.0);
            if let Some(sink) = &p.audio.sink {
                sink.set_volume(p.gain * p.volume as f32);
            }
        })
        .await
    }

    #[zbus(property(emits_changed_signal = "false"))]
    async fn position(&self) -> fdo::Result<i64> {
        on_ui(|state| state.borrow().position()).await
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    async fn can_go_next(&self) -> fdo::Result<bool> {
        on_ui(|state| next_index(&state.borrow()).is_some()).await
    }

    #[zbus(property)]
    async fn can_go_previous(&self) -> fdo::Result<bool> {
        on_ui(|state| state.borrow().can_go_previous()).await
    }

    #[zbus(property)]
    async fn can_play(&self) -> fdo::Result<bool> {
        on_ui(|state| state.borrow().can_play()).await
    }

    #[zbus(property)]
    async fn can_pause(&self) -> fdo::Result<bool> {
        on_ui(|state| state.borrow().can_pause()).await
    }

    #[zbus(property)]
    async fn can_seek(&self) -> fdo::Result<bool> {
        on_ui(|state| state.borrow().can_seek()).await
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }

    #[zbus(signal)]
    async fn seeked(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        position: i64,
    ) -> zbus::Result<()>;
}

fn micros(duration: Duration) -> i64 {
    duration.as_micros().try_into().unwrap_or(i64::MAX)
}

impl Player {
    fn playback_status(&self) -> &'static str {
        if self.audio.sink.is_none() {
            "Stopped"
        } else if self.playing {
            "Playing"
        } else {
            "Paused"
        }
    }

    fn position(&self) -> i64 {
        self.audio
            .sink
            .as_ref()
            .map_or(0, |sink| micros(sink.get_pos()))
    }

    fn track_id(&self) -> ObjectPath<'static> {
        self.current.map_or_else(
            || ObjectPath::from_static_str_unchecked("/org/mpris/MediaPlayer2/TrackList/NoTrack"),
            |_| ObjectPath::try_from(format!("/org/barflarf/track/{}", self.track_serial)).unwrap(),
        )
    }

    fn metadata(&self) -> Metadata {
        let Some(i) = self.current else {
            return HashMap::new();
        };
        let path = &self.tracks[i];
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let mut metadata = HashMap::from([
            ("mpris:trackid", Value::from(self.track_id())),
            ("xesam:title", Value::from(title)),
        ]);
        if let Some(duration) = self.duration {
            metadata.insert("mpris:length", Value::from(micros(duration)));
        }
        if let Ok(url) = Url::from_file_path(path) {
            metadata.insert("xesam:url", Value::from(String::from(url)));
        }
        metadata
    }

    fn can_go_previous(&self) -> bool {
        previous_index(self).is_some()
    }
    fn can_play(&self) -> bool {
        self.selected_track().or(self.transport_index()).is_some()
    }
    fn can_pause(&self) -> bool {
        self.can_play()
    }
    fn can_seek(&self) -> bool {
        self.audio.sink.is_some() && self.duration.is_some()
    }

    pub(super) fn publish_media(&self) {
        if let Some(media) = &self.media {
            media.update(self);
        }
    }

    pub(super) fn media_seeked(&self, position: Duration) {
        if let Some(media) = &self.media {
            let _ = media.tx.send(Event::Seeked(micros(position)));
        }
    }
}

#[derive(Default)]
struct Published {
    status: &'static str,
    track: Option<u64>,
    next: bool,
    previous: bool,
    play: bool,
    pause: bool,
    seek: bool,
}

enum Event {
    Properties(HashMap<&'static str, Value<'static>>),
    Seeked(i64),
}

pub(super) struct Publisher {
    tx: mpsc::Sender<Event>,
    published: RefCell<Published>,
}

impl Publisher {
    fn update(&self, p: &Player) {
        let mut old = self.published.borrow_mut();
        let now = Published {
            status: p.playback_status(),
            track: p.current.map(|_| p.track_serial),
            next: next_index(p).is_some(),
            previous: p.can_go_previous(),
            play: p.can_play(),
            pause: p.can_pause(),
            seek: p.can_seek(),
        };
        let mut changed = HashMap::new();
        for (name, before, after) in [
            ("CanGoNext", old.next, now.next),
            ("CanGoPrevious", old.previous, now.previous),
            ("CanPlay", old.play, now.play),
            ("CanPause", old.pause, now.pause),
            ("CanSeek", old.seek, now.seek),
        ] {
            if before != after {
                changed.insert(name, Value::from(after));
            }
        }
        if old.track != now.track {
            changed.insert("Metadata", Value::from(p.metadata()));
        }
        if old.status != now.status {
            changed.insert("PlaybackStatus", Value::from(now.status));
        }
        *old = now;
        if !changed.is_empty() {
            let _ = self.tx.send(Event::Properties(changed));
        }
    }
}

pub(super) fn connect() -> zbus::Result<Connection> {
    let connection = Builder::session()?
        .serve_at(PATH, Root)?
        .serve_at(PATH, Transport)?
        .serve_at(PATH, Launcher)?
        .build()?;
    // Never start another playlist writer while the existing instance owns the name.
    connection.request_name_with_flags(NAME, fdo::RequestNameFlags::DoNotQueue.into())?;
    Ok(connection)
}

pub(super) fn forward(paths: &[PathBuf]) -> anyhow::Result<()> {
    let uris = paths
        .iter()
        .map(Url::from_file_path)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|()| anyhow::anyhow!("Cannot convert audio path to file URI"))?;
    let connection = Connection::session()?;
    if uris.is_empty() {
        connection.call_method(Some(NAME), PATH, Some(ROOT), "Raise", &())?;
    } else {
        let uris = uris.into_iter().map(String::from).collect::<Vec<_>>();
        connection.call_method(Some(NAME), PATH, Some(LAUNCHER), "OpenFiles", &(uris,))?;
    }
    Ok(())
}

pub(super) fn attach(state: &Controller, connection: Connection) -> std::io::Result<()> {
    CONTROLLER.with(|controller| *controller.borrow_mut() = std::rc::Rc::downgrade(state));
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("barflarf-mpris".into())
        .spawn(move || {
            for event in rx {
                let result = match event {
                    Event::Properties(changed) => connection.emit_signal(
                        None::<&str>,
                        PATH,
                        "org.freedesktop.DBus.Properties",
                        "PropertiesChanged",
                        &(PLAYER, changed, Vec::<&str>::new()),
                    ),
                    Event::Seeked(position) => {
                        connection.emit_signal(None::<&str>, PATH, PLAYER, "Seeked", &(position,))
                    }
                };
                if let Err(err) = result {
                    eprintln!("Barflarf MPRIS: {err}");
                    break;
                }
            }
        })?;
    state.borrow_mut().media = Some(Publisher {
        tx,
        published: RefCell::default(),
    });
    Ok(())
}

#[test]
fn desktop_and_mpris_advertise_the_same_formats() {
    let entry = include_str!("../../pkgbuild/barflarf.desktop");
    assert_eq!(
        entry
            .lines()
            .find_map(|line| line.strip_prefix("MimeType=")),
        Some(format!("{MIME_TYPES};").as_str())
    );
}
