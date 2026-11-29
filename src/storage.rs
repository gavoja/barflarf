use std::{
    fs,
    io::{ErrorKind, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::analysis::{Analysis, decode_waveform, encode_waveform};

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    staged_file(path, bytes)?.persist(path)?;
    Ok(())
}

pub fn initialize_file(path: &Path, bytes: &[u8]) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => return Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    match staged_file(path, bytes)?.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(err) if err.error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn staged_file(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let dir = path.parent().context("No storage directory")?;
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<fs::Metadata> for Stamp {
    fn from(meta: fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

#[cfg(target_os = "linux")]
impl Stamp {
    pub fn read(path: &Path) -> std::io::Result<Self> {
        fs::metadata(path).map(Self::from)
    }
}

const ANALYSIS_VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
struct Entry {
    version: u32,
    stamp: Stamp,
    waveform: String,
    duration: Duration,
    lufs: Option<f64>,
    dbtp: Option<f64>,
}

fn cache_path(dir: &Path, key: &[u8]) -> PathBuf {
    let hash = Sha256::digest(key);
    dir.join(format!("{hash:x}.json"))
}

pub fn load_analysis(dir: &Path, key: &[u8], stamp: Stamp) -> Option<Analysis> {
    let entry: Entry = serde_json::from_slice(&fs::read(cache_path(dir, key)).ok()?).ok()?;
    if entry.version != ANALYSIS_VERSION || entry.stamp != stamp || entry.duration.is_zero() {
        return None;
    }
    Some(Analysis {
        waveform: decode_waveform(&entry.waveform)?,
        duration: entry.duration,
        lufs: entry.lufs,
        dbtp: entry.dbtp,
    })
}

pub fn save_analysis(dir: &Path, key: &[u8], stamp: Stamp, analysis: &Analysis) -> Result<()> {
    let entry = Entry {
        version: ANALYSIS_VERSION,
        stamp,
        waveform: encode_waveform(&analysis.waveform),
        duration: analysis.duration,
        lufs: analysis.lufs,
        dbtp: analysis.dbtp,
    };
    atomic_write(&cache_path(dir, key), &serde_json::to_vec(&entry)?)
}

const DEFAULT_TARGET_LUFS: f64 = -14.0;
pub const CONFIG_TEMPLATE: &str = "# Add quoted #RRGGBB values for background, text, or accent to override the UI defaults.\n[colors]\n\n[playback]\n# target_lufs = -14\n";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorOverrides {
    pub background: Option<u32>,
    pub text: Option<u32>,
    pub accent: Option<u32>,
}

pub struct Config {
    pub colors: ColorOverrides,
    pub target_lufs: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            colors: ColorOverrides::default(),
            target_lufs: DEFAULT_TARGET_LUFS,
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Self {
        let Ok(config) = text.parse::<toml::Table>() else {
            return Self::default();
        };
        let table = config.get("colors").and_then(toml::Value::as_table);
        let color = |key| {
            table
                .and_then(|t| t.get(key))
                .and_then(toml::Value::as_str)
                .and_then(|s| s.strip_prefix('#'))
                .filter(|s| s.len() == 6 && s.bytes().all(|x| x.is_ascii_hexdigit()))
                .and_then(|s| u32::from_str_radix(s, 16).ok())
        };
        let target_lufs = config
            .get("playback")
            .and_then(|playback| playback.get("target_lufs"))
            .and_then(|value| {
                value
                    .as_float()
                    .or_else(|| value.as_integer().map(|n| n as f64))
            })
            .filter(|value| value.is_finite())
            .unwrap_or(DEFAULT_TARGET_LUFS);
        Self {
            colors: ColorOverrides {
                background: color("background"),
                text: color("text"),
                accent: color("accent"),
            },
            target_lufs,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn config_only_overrides_valid_colors() {
        for input in ["", "bad [toml", CONFIG_TEMPLATE] {
            assert_eq!(Config::parse(input).colors, ColorOverrides::default());
        }
        assert_eq!(
            Config::parse("[colors]\nbackground='#abcDEF'\ntext=42\naccent='#+12345'").colors,
            ColorOverrides {
                background: Some(0xABCDEF),
                text: None,
                accent: None
            }
        );
    }

    #[test]
    fn config_accepts_finite_loudness_targets_and_defaults_otherwise() {
        for (value, expected) in [
            ("-18", -18.0),
            ("-16.5", -16.5),
            ("'-20'", -14.0),
            ("nan", -14.0),
            ("-inf", -14.0),
        ] {
            let config = Config::parse(&format!(
                "[playback]\ntarget_lufs = {value}\n[colors]\ntext = '#ABCDEF'"
            ));
            assert_eq!(config.target_lufs, expected);
            assert_eq!(config.colors.text, Some(0xABCDEF));
        }
        for input in ["", "invalid [toml", CONFIG_TEMPLATE] {
            assert_eq!(Config::parse(input).target_lufs, -14.0);
        }
    }

    #[test]
    fn initialization_creates_missing_files_without_overwriting_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let config = dir.path().join("config/barflarf/config.toml");
        let playlist = dir.path().join("data/barflarf/playlist.m3u8");
        initialize_file(&config, CONFIG_TEMPLATE.as_bytes())?;
        initialize_file(&playlist, b"")?;
        assert_eq!(fs::read_to_string(&config)?, CONFIG_TEMPLATE);
        assert_eq!(fs::read_to_string(&playlist)?, "");

        let edited = "[colors]\ntext = '#C0C0C0'\n";
        let tracks = "/audio/track.wav\n";
        fs::write(&config, edited)?;
        atomic_write(&playlist, tracks.as_bytes())?;
        initialize_file(&config, CONFIG_TEMPLATE.as_bytes())?;
        initialize_file(&playlist, b"")?;
        assert_eq!(fs::read_to_string(&config)?, edited);
        assert_eq!(fs::read_to_string(&playlist)?, tracks);
        Ok(())
    }

    #[test]
    fn cache_validates_source_and_version() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = dir.path().join("analysis");
        let track = dir.path().join("track.wav");
        fs::write(&track, b"original")?;
        let stamp = Stamp::read(&track)?;
        let result = Analysis {
            waveform: [42; crate::analysis::BUCKETS],
            duration: Duration::from_secs(3),
            lufs: Some(-20.0),
            dbtp: Some(-3.0),
        };
        let key = track.as_os_str().as_encoded_bytes();
        save_analysis(&cache, key, stamp, &result)?;
        assert_eq!(
            load_analysis(&cache, key, stamp).unwrap().waveform,
            result.waveform
        );
        fs::write(&track, b"replacement")?;
        assert!(load_analysis(&cache, key, Stamp::read(&track)?).is_none());
        let entry = cache_path(&cache, key);
        let mut stale: Entry = serde_json::from_slice(&fs::read(&entry)?)?;
        stale.version = 1;
        fs::write(entry, serde_json::to_vec(&stale)?)?;
        assert!(load_analysis(&cache, key, stamp).is_none());
        Ok(())
    }
}
