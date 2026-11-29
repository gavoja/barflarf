use std::io::Cursor;

use barflarf::analysis::{
    AnalysisProgress, BUCKETS, analyze_with_progress, decode_waveform, decode_waveform_level,
    encode_waveform, normalization_gain,
};
use symphonia::core::io::MediaSource;

struct Memory(Cursor<Vec<u8>>);

impl std::io::Read for Memory {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl std::io::Seek for Memory {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

impl MediaSource for Memory {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.0.get_ref().len() as u64)
    }
}

#[test]
fn waveform_stores_rms_and_peak_per_time_bucket() -> anyhow::Result<()> {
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
    let data = analyze_with_progress(
        Box::new(Memory(Cursor::new(wav.clone()))),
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
    let error = analyze_with_progress(
        Box::new(Memory(Cursor::new(wav))),
        Some("wav"),
        &mut Cursor::new(Vec::new()),
        |_| anyhow::bail!("analysis canceled"),
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "analysis canceled");
    assert_eq!(data.waveform[0], [0, 0]);
    assert!(data.waveform[4..].iter().all(|&bucket| bucket == [0, 0]));
    for (&bucket, expected) in data.waveform[1..4].iter().zip([
        [0.5, 1.0],
        [0.125_f32.sqrt(), 0.5],
        [0.03125_f32.sqrt(), 0.25],
    ]) {
        for (amplitude, expected) in bucket.map(decode_waveform_level).into_iter().zip(expected) {
            assert!((20.0 * (amplitude / expected).log10()).abs() < 0.16);
        }
    }
    let encoded = encode_waveform(&data.waveform);
    assert_eq!(encoded.len(), 3 + 10924);
    assert!(encoded.starts_with("v2:") && encoded.ends_with('='));
    assert_eq!(decode_waveform(&encoded), Some(data.waveform));
    assert!(decode_waveform("v2:AAAA").is_none());
    assert!(decode_waveform("v1:AAAA").is_none());
    Ok(())
}

#[test]
fn normalization_targets_loudness_unless_true_peak_limits_it() {
    let gain_db =
        |lufs, peak, target| 20.0 * normalization_gain(Some(lufs), Some(peak), target).log10();
    assert!((gain_db(-20.0, -10.0, -14.0) - 6.0).abs() < 0.0001);
    assert!((gain_db(-20.0, -10.0, -18.0) - 2.0).abs() < 0.0001);
    assert!((gain_db(-20.0, -3.0, -8.0) - 2.0).abs() < 0.0001);
    assert!((gain_db(-10.0, 0.0, -14.0) + 4.0).abs() < 0.0001);
    assert_eq!(normalization_gain(None, Some(-10.0), -18.0), 1.0);
    assert_eq!(normalization_gain(Some(-20.0), Some(f64::NAN), -18.0), 1.0);
}
