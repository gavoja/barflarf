pub mod analysis;

#[cfg(any(target_os = "linux", target_os = "android"))]
slint::include_modules!();

#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
pub use desktop::run;

#[cfg(any(target_os = "linux", target_os = "android"))]
fn bind_waveform(ui: &PlayerWindow) {
    use slint::{Model, ModelRc, VecModel};
    ui.on_waveform_columns(|levels, count| {
        let levels = levels.iter().collect::<Vec<_>>();
        ModelRc::new(VecModel::from(waveform_columns(&levels, count as usize)))
    });
}

#[cfg(any(target_os = "linux", target_os = "android", test))]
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

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    use slint::ComponentHandle;
    slint::android::init(app).unwrap();
    let ui = PlayerWindow::new().unwrap();
    bind_waveform(&ui);
    ui.set_status("Android UI prototype — playback and picker not connected".into());
    ui.set_tracks(slint::ModelRc::new(slint::VecModel::from(vec![
        PlaylistRow {
            title: "Example track".into(),
            duration: "3:24".into(),
        },
        PlaylistRow {
            title: "Another track".into(),
            duration: "5:12".into(),
        },
    ])));
    ui.set_rms_levels(slint::ModelRc::new(slint::VecModel::from(
        (0..256)
            .map(|i| (i as f32 * 0.13).sin().abs())
            .collect::<Vec<_>>(),
    )));
    let weak = ui.as_weak();
    ui.on_seek(move |fraction| weak.unwrap().set_progress(fraction));
    ui.on_select({
        let weak = ui.as_weak();
        move |index| weak.unwrap().set_selected(index)
    });
    ui.run().unwrap();
}
