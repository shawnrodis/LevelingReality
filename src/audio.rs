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
    /// Decode health: packets skipped / decode errors seen
    /// while importing (partial/corrupt files still measure).
    pub skipped_packets: u64,
    pub decode_errors: u64,
    /// Samples at/over 0.999 full scale, and non-finite samples.
    pub clipped_samples: u64,
    pub nonfinite_samples: u64,
}

pub struct Decoded {
    pub samples: Vec<f32>, // interleaved
    pub sample_rate: u32,
    pub channels: usize,
    pub bits_per_sample: Option<u32>,
    pub skipped_packets: u64,
    pub decode_errors: u64,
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
    // Reused across packets (was a fresh allocation per packet);
    // regrown only if a packet needs more room.
    let mut sample_buf: Option<symphonia::core::audio::SampleBuffer<f32>> = None;
    let (mut skipped_packets, mut decode_errors) = (0u64, 0u64);
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(symphonia::core::errors::Error::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => { skipped_packets += 1; break; }
        };
        if packet.track_id() != track.id { skipped_packets += 1; continue; }
        match decoder.decode(&packet) {
            Ok(buf) => append_f32(&buf, &mut samples, &mut sample_buf),
            Err(symphonia::core::errors::Error::DecodeError(_)) => {
                decode_errors += 1; continue;
            }
            Err(_) => { decode_errors += 1; break; }
        }
    }
    if samples.is_empty() { return Err("no audio decoded".into()); }
    Ok(Decoded { samples, sample_rate, channels: channels.max(1),
                 bits_per_sample: bits, skipped_packets, decode_errors })
}

fn append_f32(buf: &AudioBufferRef<'_>, out: &mut Vec<f32>,
              scratch: &mut Option<symphonia::core::audio::SampleBuffer<f32>>) {
    let frames = buf.frames();
    if frames == 0 { return; } // vorbis emits empty packets; symphonia panics on them
    // Convert channel-planar (any sample format) to interleaved f32
    // via symphonia's SampleBuffer, reusing the caller's buffer
    // when it has room (copy_interleaved_ref only needs capacity
    // for this packet's samples; the values are identical).
    let needed = frames * buf.spec().channels.count();
    let sb = match scratch {
        Some(sb) if sb.capacity() >= needed => sb,
        _ => scratch.insert(symphonia::core::audio::SampleBuffer::<f32>::new(
            frames as u64, *buf.spec())),
    };
    sb.copy_interleaved_ref(buf.clone());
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
    // One pass for both counts (was two full passes).
    let (mut clipped_samples, mut nonfinite_samples) = (0u64, 0u64);
    for s in &d.samples {
        if s.is_finite() {
            if s.abs() >= 0.999 { clipped_samples += 1; }
        } else {
            nonfinite_samples += 1;
        }
    }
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
        skipped_packets: d.skipped_packets,
        decode_errors: d.decode_errors,
        clipped_samples,
        nonfinite_samples,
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
pub struct ExportInfo {
    pub path: PathBuf,
    pub drive_db: f32,       // extra gain pushed into soft clip (0 = none)
    pub achieved_lufs: f32,  // measured on processed samples
    pub true_peak_db: f32,
}

/// tanh soft clip toward ceiling, Mastering Reality curve
/// family: y = ceil * tanh(x / ceil). Never hard clips,
/// |y| < ceil always. Applied 4x oversampled (sinc interp,
/// tanh, FIR decimation) to keep aliasing down.
fn soft_clip_oversampled(samples: &[f32], channels: usize, ceil: f32) -> Vec<f32> {
    let ch = channels.max(1);
    let frames = samples.len() / ch;
    // Decimation FIR: 64-tap windowed sinc at 4x rate.
    let mut fir = [0f32; 64];
    let mut fsum = 0f32;
    for (i, v) in fir.iter_mut().enumerate() {
        let d = i as f32 - 31.5;
        let sinc = if d.abs() < 1e-6 { 0.25 }
            else { (std::f32::consts::PI * d / 4.0).sin()
                   / (std::f32::consts::PI * d) };
        let win = 0.5 + 0.5 * (std::f32::consts::PI * d / 32.0).cos();
        *v = sinc * win;
        fsum += *v;
    }
    for v in &mut fir { *v /= fsum; }
    // Interp kernel (same as true-peak kernel).
    let mut kern = [[0f32; 16]; 4];
    for (pi, t) in [0.0f32, 0.25, 0.5, 0.75].iter().enumerate() {
        let mut wsum = 0f32;
        for i in 0..16 {
            let d = (7.0 + t) - i as f32;
            let sinc = if d.abs() < 1e-6 { 1.0 }
                else { (std::f32::consts::PI * d).sin()
                       / (std::f32::consts::PI * d) };
            let win = 0.5 + 0.5 * (std::f32::consts::PI * d / 8.0).cos();
            kern[pi][i] = sinc * win;
            wsum += sinc * win;
        }
        for v in &mut kern[pi] { *v /= wsum; }
    }
    let mut out = vec![0f32; samples.len()];
    for c in 0..ch {
        // 4x stream, soft clipped.
        let mut up = vec![0f32; frames * 4];
        for i in 0..frames {
            for pi in 0..4 {
                let mut acc = 0f32;
                for k in 0..16 {
                    let idx = i as isize + k as isize - 7;
                    if idx >= 0 && (idx as usize) < frames {
                        acc += samples[idx as usize * ch + c] * kern[pi][k];
                    }
                }
                up[i * 4 + pi] = ceil * (acc / ceil).tanh();
            }
        }
        // Decimate with FIR (only outputs we keep).
        for i in 0..frames {
            let center = i * 4 + 32;
            let mut acc = 0f32;
            for k in 0..64 {
                let idx = center as isize + k as isize - 63;
                if idx >= 0 && (idx as usize) < up.len() {
                    acc += up[idx as usize] * fir[k];
                }
            }
            out[i * ch + c] = acc.clamp(-ceil, ceil);
        }
    }
    out
}

fn measure_samples(samples: &[f32], channels: usize, sr: u32, tp: bool)
    -> (f32, f32) {
    let mut loud = Loudness::new();
    loud.prepare(sr as f32);
    let ch = channels.max(1);
    for i in 0..samples.len() / ch {
        let l = samples[i * ch];
        let r = if ch > 1 { samples[i * ch + 1] } else { 0.0 };
        loud.process_tp([l, r], tp);
    }
    loud.finish();
    (loud.integrated, loud.true_peak_db)
}

/// Export with optional soft clipping. When `soft_clip` and the
/// plan was ceiling-limited, push extra gain into the clipper
/// iteratively until LUFS hits `desired_lufs` (true peak stays
/// <= ceiling; 0.3 dB margin for inter-sample overshoot).
pub fn export_leveled(track: &Track, gain_db: f32, out_dir: &Path)
    -> Result<PathBuf, String> {
    Ok(export_leveled_ex(track, gain_db, gain_db, 0.0, false, out_dir)?.path)
}

/// Pick the export path for a track: `<stem> (leveled).wav`,
/// with a numeric suffix when that name is taken. `reserved`
/// holds paths already claimed by earlier tracks in the same
/// batch. Parallel export reserves every path up front, in
/// album order, so two tracks with the same file name from
/// different folders can never race onto the same output
/// file and overwrite each other.
pub fn reserve_export_path(track: &Track, out_dir: &Path,
                           reserved: &[PathBuf]) -> PathBuf {
    let stem = track.path.file_stem()
        .map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "track".into());
    let mut out = out_dir.join(format!("{stem} (leveled).wav"));
    let mut n = 2;
    while out.exists() || reserved.contains(&out) {
        out = out_dir.join(format!("{stem} (leveled {n}).wav"));
        n += 1;
    }
    out
}

pub fn export_leveled_ex(track: &Track, gain_db: f32, want_gain_db: f32,
                         ceiling_db: f32, soft_clip: bool, out_dir: &Path)
    -> Result<ExportInfo, String> {
    let out = reserve_export_path(track, out_dir, &[]);
    export_leveled_to(track, gain_db, want_gain_db, ceiling_db,
                      soft_clip, out_dir, &out)
}

/// Like [`export_leveled_ex`], but writes to a path already
/// chosen by [`reserve_export_path`].
pub fn export_leveled_to(track: &Track, gain_db: f32, want_gain_db: f32,
                         ceiling_db: f32, soft_clip: bool, out_dir: &Path,
                         out: &Path)
    -> Result<ExportInfo, String> {
    let d = decode(&track.path)
        .map_err(|e| format!("{}: re-decode for export failed: {e}", track.name))?;
    if d.skipped_packets > 0 || d.decode_errors > 0 {
        crate::diag::log(format!(
            "export re-decode {}: {} skipped packet(s), {} decode error(s)",
            track.name, d.skipped_packets, d.decode_errors));
    }
    let desired_lufs = track.lufs + want_gain_db;
    let mut drive_db = 0.0f32;
    let samples: Vec<f32> = if soft_clip && want_gain_db > gain_db + 0.01 {
        let ceil = 10f32.powf((ceiling_db - 0.3) / 20.0);
        let mut total_gain = want_gain_db;
        let mut processed = Vec::new();
        for _ in 0..5 {
            let lin = 10f32.powf(total_gain / 20.0);
            let gained: Vec<f32> = d.samples.iter().map(|s| s * lin).collect();
            processed = soft_clip_oversampled(&gained, d.channels, ceil);
            let (lufs, _) = measure_samples(&processed, d.channels,
                                            d.sample_rate, false);
            let delta = desired_lufs - lufs;
            if delta.abs() < 0.05 { break; }
            total_gain = (total_gain + delta).min(gain_db + 12.0);
        }
        drive_db = (total_gain - gain_db).max(0.0);
        processed
    } else {
        let lin = 10f32.powf(gain_db / 20.0);
        d.samples.iter().map(|s| s * lin).collect()
    };
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    write_wav(out, &samples, d.channels, d.sample_rate,
              d.bits_per_sample, &track.ext)?;
    let (achieved_lufs, true_peak_db) =
        measure_samples(&samples, d.channels, d.sample_rate, true);
    Ok(ExportInfo { path: out.to_path_buf(), drive_db,
                    achieved_lufs, true_peak_db })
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
            lufs, true_peak_db: tp, mono_corr: 1.0, ext: "wav".into(),
            skipped_packets: 0, decode_errors: 0, clipped_samples: 0, nonfinite_samples: 0 }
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
            mono_corr: 1.0, ext: "wav".into(), skipped_packets: 0,
            decode_errors: 0, clipped_samples: 0, nonfinite_samples: 0 }];
        let p = plan_gains(&t, Mode::Analyze, -14.0, -1.0);
        assert_eq!(p[0].gain_db, 0.0);
        assert!(!p[0].limited);
    }
}

#[cfg(test)]
mod soft_clip_tests {
    use super::*;
    #[test]
    fn soft_clip_reaches_target_under_ceiling() {
        // Peaky signal: quiet body + loud transients, so plain
        // gain to target would breach the ceiling.
        let dir = std::env::temp_dir().join("leveling-reality-sc-test");
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("peaky.wav");
        let spec = hound::WavSpec { channels: 2, sample_rate: 48000,
            bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&src, spec).unwrap();
        for i in 0..48000 * 4 {
            let t = i as f32 / 48000.0;
            let mut v = 0.08 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
            if i % 12000 < 60 { v += 0.9 * (1.0 - (i % 12000) as f32 / 60.0); }
            let s = (v.clamp(-1.0, 1.0) * 32767.0) as i16;
            w.write_sample(s).unwrap(); w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();
        let t = measure(&src).unwrap();
        let target = -14.0f32; let ceiling = -1.0f32;
        let plan = plan_gains(&[t.clone()], Mode::PerTrack, target, ceiling);
        assert!(plan[0].limited, "must be ceiling-limited: lufs {} tp {}",
            t.lufs, t.true_peak_db);
        let want = target - t.lufs;
        // OFF: old behavior, lands below target.
        let off = export_leveled_ex(&t, plan[0].gain_db, want, ceiling,
            false, &dir.join("off")).unwrap();
        assert_eq!(off.drive_db, 0.0);
        assert!(off.achieved_lufs < target - 0.3, "off {}", off.achieved_lufs);
        // ON: reaches target, TP <= ceiling, no hard clip.
        let on = export_leveled_ex(&t, plan[0].gain_db, want, ceiling,
            true, &dir.join("on")).unwrap();
        assert!(on.drive_db > 0.0);
        assert!((on.achieved_lufs - target).abs() < 0.35,
            "on lufs {}", on.achieved_lufs);
        assert!(on.true_peak_db <= ceiling + 0.05, "tp {}", on.true_peak_db);
        let d = decode(&on.path).unwrap();
        let max = d.samples.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(max <= 10f32.powf(ceiling / 20.0) + 0.01, "max {max}");
    }
}

#[cfg(test)]
mod parallel_tests {
    use super::*;

    fn tone(dir: &Path, name: &str, amp_db: f32, secs: u32) -> PathBuf {
        let _ = std::fs::create_dir_all(dir);
        let src = dir.join(name);
        let spec = hound::WavSpec { channels: 2, sample_rate: 48000,
            bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&src, spec).unwrap();
        let amp = 10f32.powf(amp_db / 20.0);
        for i in 0..48000 * secs {
            let v = amp * (2.0 * std::f32::consts::PI * 1000.0
                * i as f32 / 48000.0).sin();
            let s = (v * 32767.0) as i16;
            w.write_sample(s).unwrap();
            w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();
        src
    }

    #[test]
    fn parallel_measure_matches_sequential_in_order() {
        // Different lengths/levels so completion order differs
        // from input order; results must not.
        let dir = std::env::temp_dir().join("leveling-reality-par-test");
        let paths: Vec<PathBuf> = [(-12.0f32, 1u32), (-24.0, 3),
                                   (-18.0, 2), (-9.0, 1), (-30.0, 2)]
            .iter().enumerate()
            .map(|(i, (db, secs))| tone(&dir, &format!("t{i}.wav"), *db, *secs))
            .collect();
        let sequential: Vec<Track> =
            paths.iter().map(|p| measure(p).unwrap()).collect();
        let parallel = crate::parallel::map_ordered(&paths, 4,
            |_, p| measure(p).unwrap());
        for (seq, par) in sequential.iter().zip(&parallel) {
            let par = par.as_ref().unwrap();
            assert_eq!(seq.name, par.name);
            assert_eq!(seq.lufs.to_bits(), par.lufs.to_bits());
            assert_eq!(seq.true_peak_db.to_bits(),
                       par.true_peak_db.to_bits());
            assert_eq!(seq.duration_secs, par.duration_secs);
        }
    }

    #[test]
    fn reserve_export_path_never_collides() {
        let dir = std::env::temp_dir().join("leveling-reality-reserve-test");
        let _ = std::fs::create_dir_all(&dir);
        let mk = |p: &str| Track { path: p.into(),
            name: "song.wav".into(), sample_rate: 48000, channels: 2,
            bits_per_sample: Some(16), duration_secs: 1.0, lufs: -20.0,
            true_peak_db: -8.0, mono_corr: 1.0, ext: "wav".into(),
            skipped_packets: 0, decode_errors: 0, clipped_samples: 0,
            nonfinite_samples: 0 };
        // Same stem from two folders, reserved in album order.
        let a = mk("/album-a/song.wav");
        let b = mk("/album-b/song.wav");
        let first = reserve_export_path(&a, &dir, &[]);
        let second = reserve_export_path(&b, &dir, &[first.clone()]);
        let third = reserve_export_path(&b, &dir, &[first.clone(), second.clone()]);
        assert!(first.ends_with("song (leveled).wav"));
        assert!(second.ends_with("song (leveled 2).wav"));
        assert!(third.ends_with("song (leveled 3).wav"));
        // An existing file on disk is skipped the same way.
        std::fs::write(&first, b"x").unwrap();
        let again = reserve_export_path(&a, &dir, &[]);
        assert!(again.ends_with("song (leveled 2).wav"));
        let _ = std::fs::remove_file(&first);
    }
}
