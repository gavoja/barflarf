use std::{
    fs::{self, File},
    os::fd::FromRawFd,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, bail, ensure};
use jni::{
    JavaVM, jni_sig, jni_str,
    objects::{JObject, JObjectArray, JString},
    refs::Global,
};
use slint::{Color, ComponentHandle, Timer, TimerMode, android::AndroidApp};

use crate::{Metrics, PlayerWindow, bind_waveform, storage};

mod media;
mod playback;
mod view;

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

    fn directory(&self, method: &jni::strings::JNIStr) -> Result<PathBuf> {
        JavaVM::singleton()?.attach_current_thread(|env| {
            let path = env
                .call_method(
                    self.0.as_ref(),
                    method,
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

#[derive(Clone)]
struct Document {
    uri: String,
    persistent: bool,
}

#[derive(Clone)]
struct Track {
    id: u64,
    document: Document,
    name: String,
    duration: Duration,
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
    let config = platform
        .directory(jni_str!("filesPath"))?
        .join("config.toml");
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

    let _updates = view::bind(&ui);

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
                        if !media::send(playback::Command::Add(documents)) {
                            ui.set_status("Audio service is unavailable".into());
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
