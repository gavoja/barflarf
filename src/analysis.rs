use std::io::{BufReader, BufWriter, ErrorKind, Read, Seek, Write};
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ebur128::{Channel, EbuR128, Mode};
use symphonia::core::{
    audio::{Channels, SampleBuffer, SignalSpec},
    codecs::{CODEC_TYPE_NULL, DecoderOptions},
    errors::Error,
    formats::FormatOptions,
    io::{MediaSource, MediaSourceStream},
    meta::MetadataOptions,
    probe::Hint,
};

pub const BUCKETS: usize = 4096;
const MIN_DBFS: f32 = -72.0;
const DB_PER_STEP: f32 = (6.0 - MIN_DBFS) / 254.0;
const FRAME_BYTES: usize = 5;

// Each bucket is [RMS, sample peak].
pub type Waveform = [[u8; 2]; BUCKETS];

#[derive(Debug)]
pub struct Analysis {
    pub waveform: Waveform,
    pub duration: Duration,
    pub lufs: Option<f64>,
    pub dbtp: Option<f64>,
}

pub fn encode_waveform(buckets: &Waveform) -> String {
    format!("v2:{}", STANDARD.encode(buckets.as_flattened()))
}

pub fn decode_waveform(value: &str) -> Option<Waveform> {
    let bytes = STANDARD.decode(value.strip_prefix("v2:")?).ok()?;
    if bytes.len() != 2 * BUCKETS {
        return None;
    }
    bytes.as_chunks::<2>().0.try_into().ok()
}

fn encode_level(amplitude: f32) -> u8 {
    if amplitude == 0.0 {
        return 0;
    }
    let db = 20.0 * amplitude.log10();
    1 + ((db - MIN_DBFS) / DB_PER_STEP).clamp(0.0, 254.0).round() as u8
}

pub fn decode_waveform_level(level: u8) -> f32 {
    if level == 0 {
        return 0.0;
    }
    10_f32.powf((MIN_DBFS + f32::from(level - 1) * DB_PER_STEP) / 20.0)
}

pub fn normalization_gain(lufs: Option<f64>, dbtp: Option<f64>, target_lufs: f64) -> f32 {
    match (lufs, dbtp) {
        (Some(lufs), Some(dbtp))
            if lufs.is_finite() && dbtp.is_finite() && target_lufs.is_finite() =>
        {
            10_f64.powf((target_lufs - lufs).min(-1.0 - dbtp) / 20.0) as f32
        }
        _ => 1.0,
    }
}

fn itu_channel(channel: Channels) -> Option<Channel> {
    use Channels as C;
    Some(match channel {
        C::FRONT_LEFT => Channel::Left,
        C::FRONT_RIGHT => Channel::Right,
        C::FRONT_CENTRE => Channel::Center,
        C::LFE1 | C::LFE2 => Channel::Unused,
        C::REAR_LEFT => Channel::Mp135,
        C::REAR_RIGHT => Channel::Mm135,
        C::REAR_CENTRE => Channel::Mp180,
        C::SIDE_LEFT => Channel::Mp090,
        C::SIDE_RIGHT => Channel::Mm090,
        C::FRONT_LEFT_CENTRE => Channel::MpSC,
        C::FRONT_RIGHT_CENTRE => Channel::MmSC,
        C::FRONT_LEFT_WIDE => Channel::Mp060,
        C::FRONT_RIGHT_WIDE => Channel::Mm060,
        C::TOP_CENTRE => Channel::Tp000,
        C::TOP_FRONT_LEFT | C::FRONT_LEFT_HIGH => Channel::Up030,
        C::TOP_FRONT_RIGHT | C::FRONT_RIGHT_HIGH => Channel::Um030,
        C::TOP_FRONT_CENTRE | C::FRONT_CENTRE_HIGH => Channel::Up000,
        C::TOP_REAR_LEFT => Channel::Up135,
        C::TOP_REAR_RIGHT => Channel::Um135,
        C::TOP_REAR_CENTRE => Channel::Up180,
        _ => return None,
    })
}

/// The caller supplies the stream and anonymous seekable scratch storage.
/// Spooling frame energy and peak avoids trusting estimated VBR durations or
/// keeping a track's worth of PCM in memory. Audio is decoded only once.
pub fn analyze(
    source: Box<dyn MediaSource>,
    extension: Option<&str>,
    scratch: &mut (impl Read + Write + Seek),
) -> Result<Analysis> {
    analyze_with_progress(source, extension, scratch, |_| Ok(()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalysisProgress {
    Decoding(Duration),
    Waveform,
}

/// The progress callback may return an error to stop analysis.
pub fn analyze_with_progress(
    source: Box<dyn MediaSource>,
    extension: Option<&str>,
    scratch: &mut (impl Read + Write + Seek),
    mut progress: impl FnMut(AnalysisProgress) -> Result<()>,
) -> Result<Analysis> {
    let mut hint = Hint::new();
    if let Some(ext) = extension {
        hint.with_extension(ext);
    }
    let mut reader = symphonia::default::get_probe()
        .format(
            &hint,
            MediaSourceStream::new(source, Default::default()),
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )?
        .format;
    let track = reader
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow::anyhow!("No audio track"))?;
    let id = track.id;
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut meter = None;
    let mut valid_layout = true;
    let mut spec: Option<SignalSpec> = None;
    let mut samples: Option<SampleBuffer<f32>> = None;
    let mut total_frames = 0_u64;
    let mut frames = BufWriter::with_capacity(64 * 1024, scratch);

    loop {
        let packet = match reader.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != id {
            continue;
        }
        let decoded = decoder.decode(&packet)?;
        let format = *decoded.spec();
        let channels = format.channels.count();
        if let Some(first) = spec {
            ensure!(first == format, "Audio format changed mid-track");
        } else {
            let mut analyzer =
                EbuR128::new(channels as u32, format.rate, Mode::I | Mode::TRUE_PEAK)?;
            if let Some(map) = format
                .channels
                .iter()
                .map(itu_channel)
                .collect::<Option<Vec<_>>>()
            {
                analyzer.set_channel_map(&map)?;
            } else {
                valid_layout = false;
            }
            meter = Some(analyzer);
            spec = Some(format);
        }
        if samples
            .as_ref()
            .is_none_or(|s| s.capacity() < decoded.capacity() * channels)
        {
            samples = Some(SampleBuffer::new(decoded.capacity() as u64, format));
        }
        let samples = samples.as_mut().unwrap();
        samples.copy_interleaved_ref(decoded);
        let pcm = samples.samples();
        meter.as_mut().unwrap().add_frames_f32(pcm)?;
        for frame in pcm.chunks_exact(channels) {
            let mut peak: f32 = 0.0;
            let mut energy = 0.0;
            for &sample in frame {
                peak = peak.max(sample.abs());
                energy += sample * sample;
            }
            let mut record = [0; FRAME_BYTES];
            record[0] = encode_level(peak);
            record[1..].copy_from_slice(&energy.to_le_bytes());
            frames.write_all(&record)?;
        }
        total_frames += (pcm.len() / channels) as u64;
        progress(AnalysisProgress::Decoding(Duration::from_secs_f64(
            total_frames as f64 / f64::from(format.rate),
        )))?;
    }

    let (Some(spec), Some(meter), 1..) = (spec, meter, total_frames) else {
        bail!("No decoded samples");
    };
    let scratch = frames.into_inner().map_err(|e| e.into_error())?;
    scratch.rewind()?;
    let mut waveform = [[0; 2]; BUCKETS];
    let mut energies = [0.0_f64; BUCKETS];
    let mut counts = [0_u64; BUCKETS];
    let mut frames = BufReader::with_capacity(64 * 1024, scratch);
    let mut buffer = [0; 4096 * FRAME_BYTES];
    let mut frame = 0_u64;
    while frame < total_frames {
        progress(AnalysisProgress::Waveform)?;
        let count = (total_frames - frame).min(4096) as usize;
        let bytes = &mut buffer[..count * FRAME_BYTES];
        frames.read_exact(bytes)?;
        for &[peak, a, b, c, d] in bytes.as_chunks::<FRAME_BYTES>().0 {
            let bucket = (frame * BUCKETS as u64 / total_frames) as usize;
            waveform[bucket][1] = waveform[bucket][1].max(peak);
            energies[bucket] += f64::from(f32::from_le_bytes([a, b, c, d]));
            counts[bucket] += 1;
            frame += 1;
        }
    }
    for (bucket, (energy, count)) in waveform.iter_mut().zip(energies.into_iter().zip(counts)) {
        if count > 0 {
            let rms = (energy / (count as f64 * spec.channels.count() as f64)).sqrt();
            bucket[0] = encode_level(rms as f32);
        }
    }
    let mut peak: f64 = 0.0;
    for i in 0..spec.channels.count() as u32 {
        peak = peak.max(meter.true_peak(i)?);
    }
    let lufs = meter.loudness_global()?;
    Ok(Analysis {
        waveform,
        duration: Duration::from_secs_f64(total_frames as f64 / spec.rate as f64),
        lufs: (valid_layout && lufs.is_finite()).then_some(lufs),
        dbtp: (peak > 0.0 && peak.is_finite()).then(|| 20.0 * peak.log10()),
    })
}
