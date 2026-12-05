use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, ensure};
use jni::{
    EnvUnowned,
    errors::LogErrorAndDefault,
    jni_sig, jni_str,
    objects::{JObject, JObjectArray, JString},
};

use super::{
    Document, Platform, Track,
    playback::{Command, Engine, Snapshot},
};

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

pub(super) fn send(command: Command) -> bool {
    ENGINE
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|engine| engine.send(command))
}

pub(super) fn snapshot() -> Option<Arc<Snapshot>> {
    ENGINE.lock().unwrap().as_ref().map(Engine::snapshot)
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_barflarf_prototype_BarflarfService_nativeCreate<'local>(
    mut env: EnvUnowned<'local>,
    service: JObject<'local>,
) -> jni::sys::jboolean {
    env.with_env(|env| -> jni::errors::Result<_> {
        let service = env.new_global_ref(&service)?;
        match Engine::start(Platform(Arc::new(service))) {
            Ok(engine) => {
                *ENGINE.lock().unwrap() = Some(engine);
                Ok(jni::sys::JNI_TRUE)
            }
            Err(error) => {
                eprintln!("Barflarf: could not initialize audio service: {error:#}");
                Ok(jni::sys::JNI_FALSE)
            }
        }
    })
    .resolve::<LogErrorAndDefault>()
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_barflarf_prototype_BarflarfService_nativeDestroy<'local>(
    mut env: EnvUnowned<'local>,
    _service: JObject<'local>,
) {
    env.with_env(|_| -> jni::errors::Result<()> {
        ENGINE.lock().unwrap().take();
        Ok(())
    })
    .resolve::<LogErrorAndDefault>();
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_barflarf_prototype_BarflarfService_nativeCommand<'local>(
    mut env: EnvUnowned<'local>,
    _service: JObject<'local>,
    action: JString<'local>,
    argument: jni::sys::jlong,
    query: JString<'local>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let command = match action.try_to_string(env)?.as_str() {
            "play" => Command::Play(u64::try_from(argument).ok().filter(|&id| id > 0)),
            "search" => Command::Search(query.try_to_string(env)?),
            "pause" => Command::Pause,
            "duck" => Command::SetDucked(argument != 0),
            "stop" => Command::Stop,
            "next" => Command::Next,
            "previous" => Command::Previous,
            "seek" => Command::Seek(Duration::from_millis(argument.max(0) as u64)),
            _ => return Ok(()),
        };
        send(command);
        Ok(())
    })
    .resolve::<LogErrorAndDefault>();
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_barflarf_prototype_BarflarfActivity_nativeOpenDocument<'local>(
    mut env: EnvUnowned<'local>,
    _activity: JObject<'local>,
    uri: JString<'local>,
    persistent: jni::sys::jboolean,
) -> jni::sys::jboolean {
    env.with_env(|env| -> jni::errors::Result<_> {
        let accepted = send(Command::Open(Document {
            uri: uri.try_to_string(env)?,
            persistent: persistent != jni::sys::JNI_FALSE,
        }));
        Ok(if accepted {
            jni::sys::JNI_TRUE
        } else {
            jni::sys::JNI_FALSE
        })
    })
    .resolve::<LogErrorAndDefault>()
}

impl Platform {
    pub(super) fn begin_playback(&self) -> Result<()> {
        let started = jni::JavaVM::singleton()?.attach_current_thread(|env| {
            let started = env
                .call_method(
                    self.0.as_ref(),
                    jni_str!("beginPlayback"),
                    jni_sig!("()Z"),
                    &[],
                )?
                .z()?;
            Ok::<_, anyhow::Error>(started)
        })?;
        ensure!(
            started,
            "Cannot start background playback or obtain audio focus"
        );
        Ok(())
    }

    pub(super) fn end_playback(&self) {
        self.with_service(|env| {
            env.call_method(
                self.0.as_ref(),
                jni_str!("endPlayback"),
                jni_sig!("()V"),
                &[],
            )?
            .v()?;
            Ok(())
        });
    }

    pub(super) fn publish_catalog(&self, tracks: &[Track]) {
        self.with_service(|env| {
            let count = tracks
                .iter()
                .filter(|track| track.document.persistent)
                .count();
            let ids = env.new_long_array(count)?;
            let names = JObjectArray::<JString>::new(env, count, JString::null())?;
            let mut values = Vec::with_capacity(count);
            for (index, track) in tracks
                .iter()
                .filter(|track| track.document.persistent)
                .enumerate()
            {
                values.push(track.id as i64);
                env.with_local_frame(4, |env| -> Result<()> {
                    let name = JString::new(env, &track.name)?;
                    names.set_element(env, index, &name)?;
                    Ok(())
                })?;
            }
            ids.set_region(env, 0, &values)?;
            env.call_method(
                self.0.as_ref(),
                jni_str!("publishCatalog"),
                jni_sig!("([J[Ljava/lang/String;)V"),
                &[(&ids).into(), (&names).into()],
            )?
            .v()?;
            Ok(())
        });
    }

    pub(super) fn publish_state(
        &self,
        state: i32,
        track: Option<&Track>,
        position: Duration,
        previous: bool,
        next: bool,
        error: Option<&str>,
    ) {
        self.with_service(|env| {
            let id = track.map_or(0, |track| track.id as i64);
            let title = JString::new(env, track.map_or("", |track| track.name.as_str()))?;
            let duration = track.map_or(0, |track| track.duration.as_millis() as i64);
            let error = JString::new(env, error.unwrap_or_default())?;
            env.call_method(
                self.0.as_ref(),
                jni_str!("publishState"),
                jni_sig!("(IJLjava/lang/String;JJZZLjava/lang/String;)V"),
                &[
                    state.into(),
                    id.into(),
                    (&title).into(),
                    duration.into(),
                    (position.as_millis() as i64).into(),
                    previous.into(),
                    next.into(),
                    (&error).into(),
                ],
            )?
            .v()?;
            Ok(())
        });
    }

    fn with_service(&self, call: impl FnOnce(&mut jni::Env<'_>) -> Result<()>) {
        if let Err(error) = jni::JavaVM::singleton()
            .map_err(anyhow::Error::from)
            .and_then(|vm| vm.attach_current_thread(call))
        {
            eprintln!("Barflarf: could not update media service: {error:#}");
        }
    }
}
