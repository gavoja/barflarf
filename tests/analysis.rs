use std::{io::Cursor, time::Duration};

use barflarf::analysis::{
    Analysis, AnalysisProgress, BUCKETS, analyze, decode_waveform, encode_waveform, playback_gain,
};
use base64::{Engine, engine::general_purpose::STANDARD};

#[test]
fn waveform_stores_rms_per_time_bucket() -> anyhow::Result<()> {
    let frames = 2 * BUCKETS;
    let data_bytes = (frames * 4) as u32;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + data_bytes).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes());
    wav.extend(1_u16.to_le_bytes()); // PCM
    wav.extend(2_u16.to_le_bytes()); // Stereo
    wav.extend(48_000_u32.to_le_bytes());
    wav.extend(192_000_u32.to_le_bytes());
    wav.extend(4_u16.to_le_bytes());
    wav.extend(16_u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(data_bytes.to_le_bytes());
    for i in 0..frames {
        let frame = match i {
            2 => [0_i16, -32768],
            4 => [16384, 16384],
            6 => [0, 8192],
            7 => [8192, 0],
            _ => [0, 0],
        };
        for sample in frame {
            wav.extend(sample.to_le_bytes());
        }
    }
    let mut updates = Vec::new();
    let data = analyze(
        Box::new(Cursor::new(wav.clone())),
        Some("wav"),
        &mut Cursor::new(Vec::new()),
        |progress| {
            updates.push(progress);
            Ok(())
        },
    )?;
    assert!(matches!(
        updates.first(),
        Some(AnalysisProgress::Decoding(_))
    ));
    assert_eq!(updates.last(), Some(&AnalysisProgress::Waveform));
    let error = analyze(
        Box::new(Cursor::new(wav)),
        Some("wav"),
        &mut Cursor::new(Vec::new()),
        |_| anyhow::bail!("analysis canceled"),
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "analysis canceled");
    let levels = data.levels();
    assert_eq!(levels[0], 0.0);
    assert!(levels[4..].iter().all(|&level| level == 0.0));
    for (&amplitude, expected) in
        levels[1..4]
            .iter()
            .zip([0.5, 0.125_f32.sqrt(), 0.03125_f32.sqrt()])
    {
        assert!((20.0 * (amplitude / expected).log10()).abs() < 0.16);
    }
    let encoded = encode_waveform(&data.waveform);
    assert_eq!(encoded.len(), 3 + 5464);
    assert!(encoded.starts_with("v3:") && encoded.ends_with("=="));
    assert_eq!(decode_waveform(&encoded), Some(data.waveform));
    // Older [RMS, peak] payloads and other versions are rejected.
    let v2 = STANDARD.encode([0_u8; 2 * BUCKETS]);
    assert!(decode_waveform(&format!("v2:{v2}")).is_none());
    assert!(decode_waveform(&format!("v3:{v2}")).is_none());
    assert!(decode_waveform(&format!("v2:{}", &encoded[3..])).is_none());
    assert!(decode_waveform("v3:AAAA").is_none());
    Ok(())
}

#[test]
fn normalization_targets_loudness_unless_true_peak_limits_it() {
    let analysis = |lufs, dbtp| Analysis {
        waveform: [0; BUCKETS],
        duration: Duration::from_secs(1),
        lufs,
        dbtp,
    };
    let gain_db = |lufs, peak, target| {
        20.0 * playback_gain(&analysis(Some(lufs), Some(peak)), target)
            .unwrap()
            .log10()
    };
    assert!((gain_db(-20.0, -10.0, -14.0) - 6.0).abs() < 0.0001);
    assert!((gain_db(-20.0, -10.0, -18.0) - 2.0).abs() < 0.0001);
    assert!((gain_db(-20.0, -3.0, -8.0) - 2.0).abs() < 0.0001);
    assert!((gain_db(-20.0, -3.0, -14.0) - 2.0).abs() < 0.0001);
    assert!((gain_db(-10.0, 0.0, -14.0) + 4.0).abs() < 0.0001);
    // Playback requires both finite measurements.
    for (lufs, dbtp) in [
        (None, Some(-3.0)),
        (Some(-20.0), None),
        (Some(-20.0), Some(f64::INFINITY)),
        (Some(f64::NAN), Some(-3.0)),
    ] {
        assert!(playback_gain(&analysis(lufs, dbtp), -14.0).is_err());
    }
}
