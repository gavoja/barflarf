use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use super::{
    media,
    playback::{Command, Snapshot},
};
use crate::ui::{self, PlayerWindow, PlaylistRow, duration_label};

pub(super) fn bind(ui: &PlayerWindow) -> Timer {
    let rows = Rc::new(VecModel::default());
    ui.set_tracks(ModelRc::from(rows.clone()));
    let rendered = Rc::new(RefCell::new(Arc::new(Snapshot {
        status: ui.get_status().to_string(),
        ..Snapshot::default()
    })));
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(100), {
        let weak = ui.as_weak();
        let rendered = rendered.clone();
        move || {
            let (Some(ui), Some(latest)) = (weak.upgrade(), media::snapshot()) else {
                return;
            };
            let mut last = rendered.borrow_mut();
            if Arc::ptr_eq(&last, &latest) {
                return;
            }
            render(&ui, &rows, &last, &latest);
            *last = latest;
        }
    });
    let id_at = {
        let rendered = rendered.clone();
        move |i| {
            rendered
                .borrow()
                .tracks
                .get(usize::try_from(i).ok()?)
                .map(|track| track.id)
        }
    };
    ui.on_select({
        let weak = ui.as_weak();
        move |i| {
            if let Some(ui) = weak.upgrade() {
                ui.set_selected(i);
            }
        }
    });
    ui.on_play({
        let weak = ui.as_weak();
        let id_at = id_at.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                media::send(Command::Play(id_at(ui.get_selected())));
            }
        }
    });
    ui.on_toggle({
        let weak = ui.as_weak();
        let id_at = id_at.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                media::send(Command::Toggle(id_at(ui.get_selected())));
            }
        }
    });
    ui.on_activate({
        let weak = ui.as_weak();
        let id_at = id_at.clone();
        move |i| {
            if let Some(id) = id_at(i) {
                if let Some(ui) = weak.upgrade() {
                    ui.set_selected(i);
                }
                media::send(Command::Play(Some(id)));
            }
        }
    });
    ui.on_pause(|| {
        media::send(Command::Pause);
    });
    ui.on_stop(|| {
        media::send(Command::Stop);
    });
    let navigate = {
        let weak = ui.as_weak();
        let rendered = rendered.clone();
        move |delta, command| {
            let snapshot = rendered.borrow();
            // With no current track, phone navigation is relative to the selected row.
            if snapshot.current.is_none() && snapshot.pending.is_none() {
                if let Some(track) = weak.upgrade().and_then(|ui| {
                    let index = usize::try_from(ui.get_selected())
                        .ok()?
                        .checked_add_signed(delta)?;
                    snapshot.tracks.get(index)
                }) {
                    media::send(Command::Play(Some(track.id)));
                }
            } else {
                media::send(command);
            }
        }
    };
    ui.on_next({
        let navigate = navigate.clone();
        move || navigate(1, Command::Next)
    });
    ui.on_previous(move || navigate(-1, Command::Previous));
    ui.on_seek(move |fraction| {
        let snapshot = rendered.borrow();
        if fraction.is_finite()
            && let Some(track) = snapshot.current.and_then(|id| snapshot.track(id))
        {
            media::send(Command::Seek(
                track.duration.mul_f32(fraction.clamp(0.0, 1.0)),
            ));
        }
    });
    ui.on_remove_track({
        let id_at = id_at.clone();
        move |i| {
            if let Some(id) = id_at(i) {
                media::send(Command::Remove(id));
            }
        }
    });
    ui.on_reorder({
        let weak = ui.as_weak();
        let id_at = id_at.clone();
        move |delta| {
            if let Some(ui) = weak.upgrade()
                && let Some(id) = id_at(ui.get_selected())
                && let Some(index) = ui.get_selected().checked_add(delta)
            {
                media::send(Command::Move(id, index.max(0) as usize));
            }
        }
    });
    ui.on_remove({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade()
                && let Some(id) = id_at(ui.get_selected())
            {
                media::send(Command::Remove(id));
            }
        }
    });
    timer
}

fn render(ui: &PlayerWindow, rows: &VecModel<PlaylistRow>, last: &Snapshot, latest: &Snapshot) {
    let index = |id| {
        latest
            .tracks
            .iter()
            .position(|track| track.id == id)
            .map(|i| i as i32)
    };
    let now = latest.pending.or(latest.current);
    let last_now = last.pending.or(last.current);
    if !Arc::ptr_eq(&last.tracks, &latest.tracks) || now != last_now {
        let old_index = ui.get_selected().max(0) as usize;
        let old_id = last.tracks.get(old_index).map(|track| track.id);
        let next = now.filter(|_| now != last_now).or(old_id).and_then(index);
        ui.set_selected(next.unwrap_or_else(|| {
            latest
                .tracks
                .len()
                .checked_sub(1)
                .map_or(-1, |end| old_index.min(end) as i32)
        }));
        ui.set_current(latest.current.and_then(index).unwrap_or(-1));
    }
    if latest.playing != last.playing {
        ui.set_playing(latest.playing);
    }
    if !Arc::ptr_eq(&last.tracks, &latest.tracks) {
        // Edits delete, append, or move rows. Patch the model in place so the list keeps its scroll position.
        let mut ids: Vec<u64> = last.tracks.iter().map(|track| track.id).collect();
        for i in (0..ids.len()).rev() {
            if latest.track(ids[i]).is_none() {
                ids.remove(i);
                rows.remove(i);
            }
        }
        for (i, track) in latest.tracks.iter().enumerate() {
            let data = row(track);
            if ids.get(i) == Some(&track.id) {
                if rows.row_data(i).as_ref() != Some(&data) {
                    rows.set_row_data(i, data);
                }
                continue;
            }
            if let Some(from) = ids[i..].iter().position(|&id| id == track.id) {
                ids.remove(i + from);
                rows.remove(i + from);
            }
            ids.insert(i, track.id);
            rows.insert(i, data);
        }
    }
    if !Arc::ptr_eq(&last.waveform, &latest.waveform) {
        ui.set_rms_levels(ModelRc::new(VecModel::from(
            latest.waveform.as_ref().clone(),
        )));
    }
    if last.position != latest.position || last.current != latest.current {
        let duration = latest
            .current
            .and_then(|id| latest.track(id))
            .map_or(Duration::ZERO, |track| track.duration);
        ui::show_position(ui, latest.position, duration);
    }
    if last.status != latest.status {
        ui.set_status(latest.status.as_str().into());
    }
}

fn row(track: &super::Track) -> PlaylistRow {
    PlaylistRow {
        title: track.name.as_str().into(),
        duration: if track.duration.is_zero() {
            Default::default()
        } else {
            duration_label(track.duration)
        },
    }
}
