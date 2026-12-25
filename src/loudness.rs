//! BS.1770 loudness: K-weighting, gated integrated, true peak
//! (4x linear-interp oversample estimate). Adapted from Mastering
//! Reality's loudness.rs so both apps measure the same way.

use std::collections::VecDeque;
use std::f32::consts::PI;

#[derive(Clone, Copy, Default)]
pub struct Biquad {
    b0: f32, b1: f32, b2: f32, a1: f32, a2: f32,
    x1: f32, x2: f32, y1: f32, y2: f32,
}

impl Biquad {
    pub fn new() -> Self { Self { b0: 1.0, ..Default::default() } }
    fn set(&mut self, b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) {
        self.b0 = b0 / a0; self.b1 = b1 / a0; self.b2 = b2 / a0;
        self.a1 = a1 / a0; self.a2 = a2 / a0;
    }
    pub fn highpass(&mut self, sr: f32, freq: f32, q: f32) {
        let w = 2.0 * PI * freq / sr;
        let (s, c) = (w.sin(), w.cos());
        let alpha = s / (2.0 * q);
        self.set((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0,
                 1.0 + alpha, -2.0 * c, 1.0 - alpha);
    }
    pub fn highshelf(&mut self, sr: f32, freq: f32, q: f32, gain_db: f32) {
        let a = 10f32.powf(gain_db / 40.0);
        let w = 2.0 * PI * freq / sr;
        let (s, c) = (w.sin(), w.cos());
        let alpha = s / (2.0 * q);
        let sq = 2.0 * a.sqrt() * alpha;
        self.set(a * ((a + 1.0) + (a - 1.0) * c + sq),
                 -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
                 a * ((a + 1.0) + (a - 1.0) * c - sq),
                 (a + 1.0) - (a - 1.0) * c + sq,
                 2.0 * ((a - 1.0) - (a + 1.0) * c),
                 (a + 1.0) - (a - 1.0) * c - sq);
    }
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1 - self.a2 * self.y2;
        self.x2 = self.x1; self.x1 = x;
        self.y2 = self.y1; self.y1 = y;
        y
    }
    pub fn reset(&mut self) { self.x1 = 0.0; self.x2 = 0.0; self.y1 = 0.0; self.y2 = 0.0; }
}

pub struct Loudness {
    shelf: [Biquad; 2],
    hp: [Biquad; 2],
    blocks: VecDeque<f64>,
    block_sum: f64,
    block_count: usize,
    block_len: usize,
    pub integrated: f32,
    pub true_peak_db: f32,
    true_peak_lin: f32,
    prev: [f32; 2],
}

impl Default for Loudness { fn default() -> Self { Self::new() } }

impl Loudness {
    pub fn new() -> Self {
        Self {
            shelf: [Biquad::new(), Biquad::new()],
            hp: [Biquad::new(), Biquad::new()],
            blocks: VecDeque::new(), block_sum: 0.0, block_count: 0, block_len: 4800,
            integrated: -70.0, true_peak_db: -70.0, true_peak_lin: 0.0,
            prev: [0.0; 2],
        }
    }
    pub fn prepare(&mut self, sr: f32) {
        // K-weighting stage 1: high shelf +4 dB @ ~1680 Hz
        for b in &mut self.shelf { b.highshelf(sr, 1680.0, 0.707, 4.0); b.reset(); }
        // Stage 2: high-pass @ 38 Hz
        for b in &mut self.hp { b.highpass(sr, 38.0, 0.5); b.reset(); }
        self.block_len = ((sr * 0.1) as usize).max(1);
        self.reset();
    }
    pub fn reset(&mut self) {
        self.blocks.clear();
        self.block_sum = 0.0; self.block_count = 0;
        self.integrated = -70.0; self.true_peak_db = -70.0;
        self.true_peak_lin = 0.0;
        for b in &mut self.shelf { b.reset(); }
        for b in &mut self.hp { b.reset(); }
    }
    pub fn process(&mut self, frame: [f32; 2]) {
        for ch in 0..2 {
            for t in [0.25f32, 0.5, 0.75, 1.0] {
                let v = (self.prev[ch] + (frame[ch] - self.prev[ch]) * t).abs();
                if v > self.true_peak_lin {
                    self.true_peak_lin = v;
                    let db = 20.0 * (v + 1e-9).log10();
                    if db > self.true_peak_db { self.true_peak_db = db; }
                }
            }
        }
        self.prev = frame;
        let mut z = 0f64;
        for ch in 0..2 {
            let y = self.hp[ch].process(self.shelf[ch].process(frame[ch]));
            z += (y as f64) * (y as f64);
        }
        self.block_sum += z;
        self.block_count += 1;
        if self.block_count >= self.block_len {
            let mean = self.block_sum / self.block_count as f64;
            self.blocks.push_back(mean);
            self.block_sum = 0.0; self.block_count = 0;
            self.update_integrated();
        }
    }
    /// Flush a trailing partial block (short files / file end).
    pub fn finish(&mut self) {
        if self.block_count > 0 {
            let mean = self.block_sum / self.block_count as f64;
            self.blocks.push_back(mean);
            self.block_sum = 0.0; self.block_count = 0;
            self.update_integrated();
        }
    }
    fn lufs_of(mean_square: f64) -> f32 {
        if mean_square <= 0.0 { -70.0 } else { (-0.691 + 10.0 * mean_square.log10()) as f32 }
    }
    fn update_integrated(&mut self) {
        // Gated integrated: absolute gate -70 LUFS, relative -10 LU,
        // linear domain (same as Mastering Reality).
        const ABS_GATE_MS: f64 = 1.1724653045822981e-7;
        let (mut sum, mut count) = (0f64, 0usize);
        for b in &self.blocks {
            if *b > ABS_GATE_MS { sum += b; count += 1; }
        }
        if count == 0 { self.integrated = -70.0; return; }
        let ungated = sum / count as f64;
        let rel_gate_ms = ungated / 10.0;
        let (mut gsum, mut gcount) = (0f64, 0usize);
        for b in &self.blocks {
            if *b > ABS_GATE_MS && *b > rel_gate_ms {
                gsum += b; gcount += 1;
            }
        }
        if gcount == 0 { self.integrated = Self::lufs_of(ungated); return; }
        self.integrated = Self::lufs_of(gsum / gcount as f64);
    }
}

#[cfg(test)]
mod tests {
    use super::Loudness;

    fn measure(frames: &[[f32; 2]], sr: f32) -> Loudness {
        let mut l = Loudness::new();
        l.prepare(sr);
        for f in frames { l.process(*f); }
        l.finish();
        l
    }
    fn sine(freq: f32, amp: f32, secs: f32, sr: f32, stereo: bool) -> Vec<[f32; 2]> {
        (0..(sr * secs) as usize).map(|i| {
            let v = amp * (2.0 * std::f32::consts::PI * freq * i as f32 / sr).sin();
            if stereo { [v, v] } else { [v, 0.0] }
        }).collect()
    }

    #[test]
    fn silence_is_floor() {
        let l = measure(&vec![[0.0, 0.0]; 48000], 48000.0);
        assert_eq!(l.integrated, -70.0);
        assert!(l.true_peak_db <= -60.0);
    }

    #[test]
    fn full_scale_stereo_sine_near_zero_lufs() {
        // BS.1770 reference: 1 kHz sine at 0 dBFS in both channels
        // reads about 0 LUFS (K-weighting ~0 dB at 1 kHz, two
        // channels sum, -0.691 offset cancels the sine RMS).
        let l = measure(&sine(1000.0, 1.0, 3.0, 48000.0, true), 48000.0);
        assert!((l.integrated - 0.0).abs() < 0.6, "got {}", l.integrated);
        assert!((l.true_peak_db - 0.0).abs() < 0.1, "tp {}", l.true_peak_db);
    }

    #[test]
    fn minus_14_sine_reads_minus_14() {
        let amp = 10f32.powf(-14.0 / 20.0);
        let l = measure(&sine(1000.0, amp, 3.0, 48000.0, true), 48000.0);
        assert!((l.integrated + 14.0).abs() < 0.6, "got {}", l.integrated);
    }

    #[test]
    fn mono_reads_3db_below_stereo() {
        let s = measure(&sine(1000.0, 0.5, 3.0, 48000.0, true), 48000.0);
        let m = measure(&sine(1000.0, 0.5, 3.0, 48000.0, false), 48000.0);
        assert!(((s.integrated - m.integrated) - 3.01).abs() < 0.3,
            "stereo {} mono {}", s.integrated, m.integrated);
    }

    #[test]
    fn gain_shifts_lufs_one_to_one() {
        let a = measure(&sine(440.0, 0.1, 3.0, 44100.0, true), 44100.0);
        let b = measure(&sine(440.0, 0.2, 3.0, 44100.0, true), 44100.0);
        assert!(((b.integrated - a.integrated) - 6.02).abs() < 0.2);
    }
}
