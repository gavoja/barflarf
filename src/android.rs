use std::{
    cell::RefCell,
    fs::{self, File},
    io::{Seek, SeekFrom},
    os::fd::FromRawFd,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use jni::{
    JavaVM, jni_sig, jni_str,
    objects::{JObject, JObjectArray, JString},
    refs::Global,
};
use slint::{Color, ComponentHandle, ModelRc, Timer, TimerMode, VecModel, android::AndroidApp};

use crate::{Metrics, PlayerWindow, PlaylistRow, bind_waveform, storage};

mod playback;

#[derive(Clone)]
struct Platform(Arc<Global<JObject<'static>>>);

impl Platform {
    fn new(app: &AndroidApp) -> Result<Self> {
        // AndroidApp owns the VM and the global reference for the activity.
        let vm = JavaVM::singleton()
            .unwrap_or_else(|_| unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) });
        vm.attach_current_thread(|env| {
            let ptr = app.activity_as_ptr().cast();
            // Borrow the activity reference while building our own global reference.
            let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&ptr)? };
            Ok(Self(Arc::new(env.new_global_ref(activity)?)))
        })
    }

    fn pick(&self) -> Result<()> {
        JavaVM::singleton()?.attach_current_thread(|env| {
            env.call_method(self.0.as_ref(), jni_str!("pickAudio"), jni_sig!("()V"), &[])?
                .v()?;
            Ok(())
        })
    }

    fn take_picked(&self) -> Result<Option<Vec<Document>>> {
        JavaVM::singleton()?.attach_current_thread(|env| {
            let result = env
                .call_method(
                    self.0.as_ref(),
                    jni_str!("takePickedAudio"),
                    jni_sig!("()[Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            if result.is_null() {
                return Ok(None);
            }
            let array = JObjectArray::<JString>::cast_local(env, result)?;
            let len = array.len(env)?;
            if len == 1 {
                bail!("{}", array.get_element(env, 0)?.try_to_string(env)?);
            }
            ensure!(len.is_multiple_of(2), "Invalid picker result");
            let documents = (0..len)
                .step_by(2)
                .map(|index| {
                    env.with_local_frame(4, |env| {
                        Ok(Document {
                            uri: array.get_element(env, index)?.try_to_string(env)?,
                            persistent: array.get_element(env, index + 1)?.try_to_string(env)?
                                == "1",
                        })
                    })
                })
                .collect::<Result<_>>()?;
            Ok(Some(documents))
        })
    }

    fn name(&self, uri: &str) -> Result<Option<String>> {
        JavaVM::singleton()?.attach_current_thread(|env| {
            let arg = JString::new(env, uri)?;
            let name = env
                .call_method(
                    self.0.as_ref(),
                    jni_str!("documentName"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                    &[(&arg).into()],
                )?
                .l()?;
            if name.is_null() {
                return Ok(None);
            }
            Ok(Some(env.cast_local::<JString>(name)?.try_to_string(env)?))
        })
    }

    fn cache_path(&self) -> Result<PathBuf> {
        JavaVM::singleton()?.attach_current_thread(|env| {
            let path = env
                .call_method(
                    self.0.as_ref(),
                    jni_str!("cachePath"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            Ok(env.cast_local::<JString>(path)?.try_to_string(env)?.into())
        })
    }

    fn open(&self, uri: &str) -> Result<File> {
        let fd: i32 = JavaVM::singleton()?.attach_current_thread(|env| -> Result<_> {
            let arg = JString::new(env, uri)?;
            Ok(env
                .call_method(
                    self.0.as_ref(),
                    jni_str!("openAudio"),
                    jni_sig!("(Ljava/lang/String;)I"),
                    &[(&arg).into()],
                )?
                .i()?)
        })?;
        ensure!(fd >= 0, "Invalid document descriptor");
        // Java detached and transferred ownership of the read-only descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

struct Document {
    uri: String,
    persistent: bool,
}

struct Track {
    document: Document,
    name: String,
}

fn load_playlist(path: &Path) -> Result<Vec<Document>> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    Ok(content
        .lines()
        .filter(|line| line.starts_with("content://"))
        .map(|line| Document {
            uri: line.to_owned(),
            persistent: true,
        })
        .collect())
}

fn save_playlist(path: &Path, tracks: &[Track]) -> Result<()> {
    let mut text = String::new();
    for track in tracks.iter().filter(|track| track.document.persistent) {
        let uri = &track.document.uri;
        ensure!(!uri.contains(['\n', '\r']), "Invalid playlist reference");
        text.push_str(uri);
        text.push('\n');
    }
    storage::atomic_write(path, text.as_bytes())
}

pub(super) fn run(app: AndroidApp) -> Result<()> {
    let platform = Platform::new(&app)?;
    let files = app.internal_data_path().context("No app data directory")?;
    let path = files.join("playlist.m3u8");
    let config = files.join("config.toml");
    let cache = platform.cache_path()?.join("analysis");
    storage::initialize_file(&path, b"")?;
    storage::initialize_file(&config, storage::CONFIG_TEMPLATE.as_bytes())?;
    let restored = load_playlist(&path);
    slint::android::init(app)?;
    let ui = PlayerWindow::new()?;
    ui.global::<Metrics>().set_is_android(true);
    bind_waveform(&ui);
    ui.set_status("Tap + to add audio".into());
    if let Ok(text) = fs::read_to_string(&config) {
        let colors = storage::Config::parse(&text).colors;
        let color = |rgb| Color::from_argb_encoded(0xff00_0000 | rgb);
        if let Some(rgb) = colors.background {
            ui.set_canvas(color(rgb));
        }
        if let Some(rgb) = colors.text {
            ui.set_ink(color(rgb));
        }
        if let Some(rgb) = colors.accent {
            ui.set_accent(color(rgb));
        }
    }

    let tracks = Rc::new(RefCell::new(Vec::<Track>::new()));
    let rows = Rc::new(VecModel::default());
    ui.set_tracks(ModelRc::from(rows.clone()));
    playback::bind(
        &ui,
        platform.clone(),
        tracks.clone(),
        rows.clone(),
        path.clone(),
        config,
        cache,
    )?;

    let (jobs, work) = mpsc::channel::<(Vec<Document>, bool)>();
    let (results, done) = mpsc::channel();
    let weak = ui.as_weak();
    let worker_platform = platform.clone();
    std::thread::spawn(move || {
        for (documents, restoring) in work {
            let mut tracks = Vec::new();
            let mut errors = 0;
            for document in documents {
                let name = worker_platform
                    .name(&document.uri)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "Audio document".into());
                let probe = (|| -> Result<()> {
                    let mut file = worker_platform.open(&document.uri)?;
                    ensure!(file.seek(SeekFrom::End(0))? > 0, "Empty document");
                    file.rewind()?;
                    Ok(())
                })();
                if probe.is_err() {
                    errors += 1;
                    if !restoring {
                        continue;
                    }
                }
                tracks.push(Track { document, name });
            }
            if results.send((tracks, restoring, errors)).is_err()
                || weak
                    .upgrade_in_event_loop(|ui| ui.invoke_picker_ready())
                    .is_err()
            {
                break;
            }
        }
    });
    if let Ok(documents) = restored {
        if !documents.is_empty() {
            jobs.send((documents, true))?;
        }
    } else {
        ui.set_status("Could not read the playlist".into());
    }
    ui.on_picker_ready({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            while let Ok((added, restoring, errors)) = done.try_recv() {
                let mut tracks = tracks.borrow_mut();
                let start = tracks.len();
                let count = added.len();
                let temporary = added.iter().any(|track| !track.document.persistent);
                for track in added {
                    rows.push(PlaylistRow {
                        title: track.name.as_str().into(),
                        duration: "".into(),
                    });
                    tracks.push(track);
                }
                if count != 0 && ui.get_selected() < 0 {
                    ui.set_selected(start as i32);
                }
                let status = if !restoring && count != 0 && save_playlist(&path, &tracks).is_err() {
                    "Could not save the playlist"
                } else if errors != 0 {
                    "Some files cannot be opened or do not support seeking"
                } else if temporary {
                    "Some documents are available for this session only"
                } else {
                    ""
                };
                ui.set_status(status.into());
            }
        }
    });

    let picker_timer = Rc::new(Timer::default());
    ui.on_add({
        let weak = ui.as_weak();
        let timer = picker_timer.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if timer.running() {
                return;
            }
            if platform.pick().is_err() {
                ui.set_status("Could not open the audio file picker".into());
                return;
            }
            let weak = weak.clone();
            let platform = platform.clone();
            let jobs = jobs.clone();
            let stop = Rc::downgrade(&timer);
            timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
                let picked = platform.take_picked();
                if matches!(picked, Ok(None)) {
                    return;
                }
                if let Some(timer) = stop.upgrade() {
                    timer.stop();
                }
                let Some(ui) = weak.upgrade() else { return };
                match picked {
                    Ok(Some(documents)) if !documents.is_empty() => {
                        if jobs.send((documents, false)).is_err() {
                            ui.set_status("Could not open the selected documents".into());
                        }
                    }
                    Err(error) => ui.set_status(error.to_string().into()),
                    _ => {}
                }
            });
        }
    });
    ui.run()?;
    Ok(())
}
