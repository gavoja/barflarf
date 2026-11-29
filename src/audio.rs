use std::{fs::File, io::BufReader, path::Path};

use anyhow::{Result, ensure};
use rodio::{Decoder, OutputStream, OutputStreamBuilder, Sink};

use crate::analysis::{Analysis, normalization_gain};

pub type TrackDecoder = Decoder<BufReader<File>>;

pub fn playback_gain(data: &Analysis, target_lufs: f64) -> Result<f32> {
    ensure!(
        data.lufs.is_some_and(f64::is_finite) && data.dbtp.is_some_and(f64::is_finite),
        "Cannot normalize track: no valid loudness and true-peak measurements"
    );
    Ok(normalization_gain(data.lufs, data.dbtp, target_lufs))
}

pub fn decode(file: File, path: &Path) -> Result<TrackDecoder> {
    let len = file.metadata()?.len();
    let mut builder = Decoder::builder()
        .with_data(BufReader::new(file))
        .with_byte_len(len)
        .with_seekable(true)
        .with_gapless(true);
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        builder = builder.with_hint(ext);
    }
    Ok(builder.build()?)
}

#[derive(Default)]
pub struct Audio {
    pub sink: Option<Sink>,
    stream: Option<OutputStream>,
}

impl Audio {
    pub fn start(&mut self, source: TrackDecoder, gain: f32, paused: bool) -> Result<()> {
        if self.stream.is_none() {
            let mut stream = OutputStreamBuilder::open_default_stream()?;
            stream.log_on_drop(false);
            self.stream = Some(stream);
        }
        let sink = Sink::connect_new(self.stream.as_ref().unwrap().mixer());
        sink.set_volume(gain);
        if paused {
            sink.pause();
        }
        sink.append(source);
        self.sink = Some(sink);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.sink = None;
        self.stream = None;
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use rodio::Source;
    use std::{process::Command, time::Duration};

    // Run explicitly: cargo test -- --include-ignored (requires FFmpeg).
    #[test]
    #[ignore = "requires FFmpeg with libmp3lame and libvorbis"]
    fn linux_codecs_decode_analyze_and_seek() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (ext, codec, vbr) in [
            ("wav", "pcm_s16le", false),
            ("flac", "flac", false),
            ("mp3", "libmp3lame", true),
            ("ogg", "libvorbis", true),
            ("m4a", "aac", false),
        ] {
            let path = dir.path().join(format!("test.{ext}"));
            let mut cmd = Command::new("ffmpeg");
            cmd.args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=997:duration=2:sample_rate=48000",
                "-c:a",
                codec,
            ]);
            if vbr {
                cmd.args(["-q:a", "4"]);
            }
            assert!(cmd.arg(&path).status()?.success(), "{ext}");
            let result = crate::analysis::analyze(
                Box::new(File::open(&path)?),
                Some(ext),
                &mut tempfile::tempfile()?,
            )?;
            assert!(
                (1.95..2.05).contains(&result.duration.as_secs_f64()),
                "{ext}: {result:?}"
            );
            assert!((-23.0..-18.0).contains(&result.lufs.unwrap()), "{ext}");
            assert!((-20.0..-14.0).contains(&result.dbtp.unwrap()), "{ext}");
            assert!(
                result.waveform[128..3968]
                    .iter()
                    .all(|&[rms, peak]| rms > 0 && peak >= rms),
                "{ext}"
            );
            let mut source = decode(File::open(&path)?, &path)?;
            assert!(source.next().is_some(), "{ext}");
            source.try_seek(Duration::from_millis(1200)).unwrap();
            let count = source.count();
            assert!(
                (35_000..42_000).contains(&count),
                "{ext}: {count} remaining samples"
            );
            let mut source = decode(File::open(&path)?, &path)?;
            source.try_seek(Duration::from_millis(1200)).unwrap();
            source.try_seek(Duration::from_millis(250)).unwrap();
            let count = source.count();
            assert!(
                (81_000..87_000).contains(&count),
                "{ext}: {count} remaining samples after backward seek"
            );
        }
        Ok(())
    }
}
