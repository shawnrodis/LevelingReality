//! Decode (WAV/FLAC/MP3 via symphonia), measure, gain, export.
//! Originals are never touched; exports are new files.

use crate::loudness::Loudness;
use std::path::{Path, PathBuf};
use symphonia::core::audio::AudioBufferRef;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

#[derive(Clone, Debug)]
pub struct Track {
    pub path: PathBuf,
    pub name: String,
    pub sample_rate: u32,
    pub channels: usize,
    pub bits_per_sample: Option<u32>,
    pub duration_secs: f64,
    pub lufs: f32,
    pub true_peak_db: f32,
    /// Mono correlation +1 (identical) .. -1 (out of phase); mono = +1.
    pub mono_corr: f32,
    pub ext: String,
}

pub struct Decoded {
    pub samples: Vec<f32>, // interleaved
    pub sample_rate: u32,
    pub channels: usize,
    pub bits_per_sample: Option<u32>,
}

pub fn decode(path: &Path) -> Result<Decoded, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| format!("could not read file: {e}"))?;
    let mut format = probed.format;
    let track = format.tracks().iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        .ok_or("no audio track found")?
        .clone();
    let sample_rate = track.codec_params.sample_rate.ok_or("unknown sample rate")?;
    let channels = track.codec_params.channels.map(|c| c.count()).unwrap_or(2);
    let bits = track.codec_params.bits_per_sample;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("decoder: {e}"))?;
    let mut samples: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(symphonia::core::errors::Error::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => break,
        };
        if packet.track_id() != track.id { continue; }
        match decoder.decode(&packet) {
            Ok(buf) => append_f32(&buf, &mut samples),
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(_) => break,
        }
    }
    if samples.is_empty() { return Err("no audio decoded".into()); }
    Ok(Decoded { samples, sample_rate, channels: channels.max(1), bits_per_sample: bits })
}

fn append_f32(buf: &AudioBufferRef<'_>, out: &mut Vec<f32>) {
    let ch = buf.spec().channels.count();
    let frames = buf.frames();
    if frames == 0 { return; } // vorbis emits empty packets; symphonia panics on them
    // Convert channel-planar (any sample format) to interleaved f32
    // via symphonia's SampleBuffer.
    let mut sb = symphonia::core::audio::SampleBuffer::<f32>::new(
        frames as u64, *buf.spec());
    sb.copy_interleaved_ref(buf.clone());
    let _ = ch;
    out.extend_from_slice(sb.samples());
}

pub fn measure(path: &Path) -> Result<Track, String> {
    let d = decode(path)?;
    Ok(measure_decoded(path, &d))
}

pub fn measure_decoded(path: &Path, d: &Decoded) -> Track {
    let mut loud = Loudness::new();
    loud.prepare(d.sample_rate as f32);
    let ch = d.channels;
    let frames = d.samples.len() / ch.max(1);
    let (mut sxy, mut sxx, mut syy) = (0f64, 0f64, 0f64);
    for i in 0..frames {
        let l = d.samples[i * ch];
        let r = if ch > 1 { d.samples[i * ch + 1] } else { 0.0 };
        loud.process([l, r]);
        if ch > 1 {
            sxy += l as f64 * r as f64;
            sxx += l as f64 * l as f64;
            syy += r as f64 * r as f64;
        }
    }
    loud.finish();
    let mono_corr = if ch > 1 && sxx > 0.0 && syy > 0.0 {
        (sxy / (sxx.sqrt() * syy.sqrt())) as f32
    } else { 1.0 };
    Track {
        path: path.to_path_buf(),
        name: path.file_name().map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        sample_rate: d.sample_rate,
        channels: ch,
        bits_per_sample: d.bits_per_sample,
        duration_secs: frames as f64 / d.sample_rate as f64,
        lufs: loud.integrated,
        true_peak_db: loud.true_peak_db,
        mono_corr,
        ext: path.extension().and_then(|e| e.to_str()).unwrap_or("")
            .to_ascii_lowercase(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Every track lands on the target LUFS.
    PerTrack,
    /// Keep relative balance; shift the whole album so its
    /// energy-average LUFS hits the target.
    AlbumAverage,
    /// Measure only: no gain, no audio export, report only.
    Analyze,
}

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub gain_db: f32,
    pub limited: bool, // ceiling clamped the gain
    pub silent: bool,
}

pub fn album_average_lufs(tracks: &[Track]) -> Option<f32> {
    let vals: Vec<f32> = tracks.iter().map(|t| t.lufs).filter(|v| *v > -69.0).collect();
    if vals.is_empty() { return None; }
    let mean_energy: f64 = vals.iter()
        .map(|v| 10f64.powf(*v as f64 / 10.0)).sum::<f64>() / vals.len() as f64;
    Some((10.0 * mean_energy.log10()) as f32)
}

pub fn plan_gains(tracks: &[Track], mode: Mode, target: f32, ceiling: f32) -> Vec<Plan> {
    let offset = match mode {
        Mode::PerTrack | Mode::Analyze => 0.0,
        Mode::AlbumAverage => album_average_lufs(tracks)
            .map(|avg| target - avg).unwrap_or(0.0),
    };
    tracks.iter().map(|t| {
        if mode == Mode::Analyze {
            return Plan { gain_db: 0.0, limited: false, silent: t.lufs <= -69.0 };
        }
        if t.lufs <= -69.0 {
            return Plan { gain_db: 0.0, limited: false, silent: true };
        }
        let want = match mode {
            Mode::PerTrack => target - t.lufs,
            Mode::AlbumAverage => offset,
            Mode::Analyze => 0.0,
        };
        let max_gain = ceiling - t.true_peak_db;
        let gain = want.min(max_gain);
        Plan { gain_db: gain, limited: gain < want - 0.001, silent: false }
    }).collect()
}

/// Export one leveled copy into `out_dir` as WAV. WAV sources
/// keep bit depth (16/24/32 int, 32 float); FLAC exports as
/// lossless WAV at the same bit depth; MP3 exports as WAV so
/// nothing is re-lossy'd. (flacenc output was not readable by
/// symphonia in testing, so no FLAC writing for now.)
/// Returns the written path. Never overwrites an existing file:
/// a numeric suffix is added instead.
pub fn export_leveled(track: &Track, gain_db: f32, out_dir: &Path) -> Result<PathBuf, String> {
    let d = decode(&track.path)?;
    let lin = 10f32.powf(gain_db / 20.0);
    let samples: Vec<f32> = d.samples.iter().map(|s| s * lin).collect();
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let stem = track.path.file_stem()
        .map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "track".into());
    let out_ext = "wav";
    let mut out = out_dir.join(format!("{stem} (leveled).{out_ext}"));
    let mut n = 2;
    while out.exists() {
        out = out_dir.join(format!("{stem} (leveled {n}).{out_ext}"));
        n += 1;
    }
    write_wav(&out, &samples, d.channels, d.sample_rate,
              d.bits_per_sample, &track.ext)?;
    Ok(out)
}

fn write_wav(path: &Path, samples: &[f32], channels: usize, sr: u32,
             bits: Option<u32>, src_ext: &str) -> Result<(), String> {
    // MP3 sources have no meaningful bit depth: 16-bit WAV.
    let (bits, float) = match (src_ext, bits) {
        ("wav", Some(32)) => (32, true),
        ("wav", Some(b @ (16 | 24))) => (b as u16, false),
        ("flac", Some(b @ (16 | 24))) => (b as u16, false),
        _ => (16, false),
    };
    let spec = hound::WavSpec {
        channels: channels as u16,
        sample_rate: sr,
        bits_per_sample: bits,
        sample_format: if float { hound::SampleFormat::Float } else { hound::SampleFormat::Int },
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| e.to_string())?;
    if float {
        for s in samples { w.write_sample(*s).map_err(|e| e.to_string())?; }
    } else {
        let max = ((1i64 << (bits - 1)) - 1) as f32;
        for s in samples {
            let v = (s.clamp(-1.0, 1.0) * max).round() as i32;
            w.write_sample(v).map_err(|e| e.to_string())?;
        }
    }
    w.finalize().map_err(|e| e.to_string())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn track(lufs: f32, tp: f32) -> Track {
        Track { path: "x.wav".into(), name: "x.wav".into(), sample_rate: 48000,
            channels: 2, bits_per_sample: Some(16), duration_secs: 1.0,
            lufs, true_peak_db: tp, mono_corr: 1.0, ext: "wav".into() }
    }

    #[test]
    fn per_track_equalizes() {
        let t = vec![track(-20.0, -8.0), track(-10.0, -3.0)];
        let p = plan_gains(&t, Mode::PerTrack, -14.0, -1.0);
        assert!((p[0].gain_db - 6.0).abs() < 0.01 && !p[0].limited);
        assert!((p[1].gain_db + 4.0).abs() < 0.01);
    }

    #[test]
    fn ceiling_clamps_and_flags() {
        // Wants +6 but peak at -0.5 with -1 ceiling: gain capped -0.5.
        let t = vec![track(-20.0, -0.5)];
        let p = plan_gains(&t, Mode::PerTrack, -14.0, -1.0);
        assert!((p[0].gain_db + 0.5).abs() < 0.01 && p[0].limited);
    }

    #[test]
    fn album_average_preserves_balance() {
        let t = vec![track(-20.0, -9.0), track(-16.0, -9.0)];
        let avg = album_average_lufs(&t).unwrap();
        let p = plan_gains(&t, Mode::AlbumAverage, -14.0, -1.0);
        assert!((p[0].gain_db - p[1].gain_db).abs() < 0.001);
        assert!(((avg + p[0].gain_db) + 14.0).abs() < 0.01);
    }

    #[test]
    fn silent_track_gets_no_gain() {
        let t = vec![track(-70.0, -70.0)];
        let p = plan_gains(&t, Mode::PerTrack, -14.0, -1.0);
        assert_eq!(p[0].gain_db, 0.0);
        assert!(p[0].silent);
    }

    #[test]
    fn wav_roundtrip_measures_and_exports() {
        let dir = std::env::temp_dir().join("leveling-reality-test");
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("tone.wav");
        let spec = hound::WavSpec { channels: 2, sample_rate: 48000,
            bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&src, spec).unwrap();
        let amp = 10f32.powf(-20.0 / 20.0);
        for i in 0..48000 * 2 {
            let v = amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48000.0).sin();
            let s = (v * 32767.0) as i16;
            w.write_sample(s).unwrap();
            w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();
        let t = measure(&src).unwrap();
        assert!((t.lufs + 20.0).abs() < 0.7, "lufs {}", t.lufs);
        assert!((t.mono_corr - 1.0).abs() < 0.01);
        let plan = plan_gains(&[t.clone()], Mode::PerTrack, -14.0, -1.0);
        let out = export_leveled(&t, plan[0].gain_db, &dir.join("out")).unwrap();
        let t2 = measure(&out).unwrap();
        assert!((t2.lufs + 14.0).abs() < 0.7, "after {}", t2.lufs);
        assert!(t2.true_peak_db <= -0.9, "tp {}", t2.true_peak_db);
        // Original untouched, export never overwrites.
        let out2 = export_leveled(&t, plan[0].gain_db, &dir.join("out")).unwrap();
        assert_ne!(out, out2);
    }

}

#[cfg(test)]
mod analyze_tests {
    use super::*;
    #[test]
    fn analyze_mode_applies_no_gain() {
        let t = vec![Track { path: "x.wav".into(), name: "x.wav".into(),
            sample_rate: 48000, channels: 2, bits_per_sample: Some(16),
            duration_secs: 1.0, lufs: -20.0, true_peak_db: -0.5,
            mono_corr: 1.0, ext: "wav".into() }];
        let p = plan_gains(&t, Mode::Analyze, -14.0, -1.0);
        assert_eq!(p[0].gain_db, 0.0);
        assert!(!p[0].limited);
    }
}
