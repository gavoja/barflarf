//! Slint bindings and display helpers shared by the Linux and Android players.

use std::time::Duration;

use slint::{Color, Model, ModelRc, SharedString, VecModel};

use crate::storage::ColorOverrides;

slint::include_modules!();

pub fn bind_waveform(ui: &PlayerWindow) {
    ui.on_waveform_columns(|levels, count| {
        let levels = levels.iter().collect::<Vec<_>>();
        ModelRc::new(VecModel::from(waveform_columns(&levels, count as usize)))
    });
}

/// The colors defined in Slint, used for any color the config does not override.
pub fn default_colors(ui: &PlayerWindow) -> [Color; 3] {
    [ui.get_canvas(), ui.get_ink(), ui.get_accent()]
}

pub fn apply_colors(ui: &PlayerWindow, defaults: [Color; 3], colors: ColorOverrides) {
    let color = |value: Option<u32>, default| {
        value.map_or(default, |rgb| Color::from_argb_encoded(0xFF00_0000 | rgb))
    };
    ui.set_canvas(color(colors.background, defaults[0]));
    ui.set_ink(color(colors.text, defaults[1]));
    ui.set_accent(color(colors.accent, defaults[2]));
}

pub fn show_position(ui: &PlayerWindow, position: Duration, duration: Duration) {
    let progress = if duration.is_zero() {
        0.0
    } else {
        (position.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
    };
    if ui.get_progress() != progress {
        ui.set_progress(progress);
    }
    let elapsed = duration_label(position);
    if ui.get_elapsed() != elapsed {
        ui.set_elapsed(elapsed);
    }
}

pub fn duration_label(duration: Duration) -> SharedString {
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

fn waveform_columns(levels: &[f32], count: usize) -> Vec<f32> {
    if levels.is_empty() {
        return Vec::new();
    }
    let scale = levels.iter().copied().fold(0.0, f32::max);
    if scale == 0.0 {
        return vec![0.0; count];
    }
    if count > levels.len() {
        // Sample the bucket at each column's center without interpolating amplitudes.
        return (0..count)
            .map(|i| levels[(2 * i + 1) * levels.len() / (2 * count)] / scale)
            .collect();
    }
    // RMS is the square root of average energy; do not average amplitudes directly.
    (0..count)
        .map(|i| {
            let start = i * levels.len() / count;
            let end = (i + 1) * levels.len() / count;
            let energy: f32 = levels[start..end].iter().map(|x| x * x).sum();
            (energy / (end - start) as f32).sqrt() / scale
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn waveform_columns_average_energy_and_keep_fixed_width_sampling() {
        for scale in [1.0, 100.0] {
            let levels = [0.0, scale, 0.0, 0.5 * scale, 0.0];
            let merged = waveform_columns(&levels, 2);
            assert!((merged[0] - 0.5_f32.sqrt()).abs() < 1e-6);
            assert!((merged[1] - (0.25_f32 / 3.0).sqrt()).abs() < 1e-6);
            assert_eq!(waveform_columns(&levels, 5), [0.0, 1.0, 0.0, 0.5, 0.0]);
            assert_eq!(
                waveform_columns(&levels, 8),
                [0.0, 0.0, 1.0, 0.0, 0.0, 0.5, 0.0, 0.0]
            );
        }
        assert_eq!(waveform_columns(&[0.0; 5], 8), [0.0; 8]);
        assert!(waveform_columns(&[], 3).is_empty());
    }
}
