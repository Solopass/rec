use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub const BLOCK_LEN: usize = 512;
const FFT_LEN: usize = BLOCK_LEN * 2; // 1024
const PARTITIONS: usize = 16; // ~170.7 ms echo tail at 48 kHz
const REF_HIST_LEN: usize = 16_384; // ~341 ms circular history at 48 kHz
const LAG_EST_WINDOW: usize = 2048;
const CAUSAL_LAG_MARGIN: usize = BLOCK_LEN / 4;

struct RefState {
    hist: VecDeque<f32>,
    total_written: u64,
    generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadBlockStatus {
    pub has_block: bool,
    pub gen_changed: bool,
    pub reanchored: bool,
}

/// Shared mono 48 kHz far-end reference buffer fed by desktop loopback and read by mic AEC.
pub struct AecReference {
    state: Mutex<RefState>,
}

impl AecReference {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(RefState {
                hist: VecDeque::with_capacity(REF_HIST_LEN + 1024),
                total_written: 0,
                generation: 0,
            }),
        })
    }

    /// Clear all buffered far-end history (e.g., on playback device reconnect).
    pub fn clear(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.hist.clear();
            s.total_written = 0;
            s.generation = s.generation.wrapping_add(1);
        }
    }

    /// Downmix interleaved stereo f32le bytes to mono and append to the bounded history buffer.
    pub fn push_stereo_f32le(&self, bytes: &[u8]) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        for frame in bytes.as_chunks::<8>().0 {
            let l_raw = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
            let r_raw = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
            let l = if l_raw.is_finite() { l_raw } else { 0.0 };
            let r = if r_raw.is_finite() { r_raw } else { 0.0 };
            s.hist.push_back(0.5 * (l + r));
            s.total_written += 1;
        }
        if s.hist.len() > REF_HIST_LEN {
            let drop_n = s.hist.len() - REF_HIST_LEN;
            s.hist.drain(..drop_n);
        }
    }

    /// Read the next strictly contiguous `BLOCK_LEN` samples using `read_pos` and `read_gen`.
    pub fn read_contiguous_block(
        &self,
        read_pos: &mut u64,
        read_gen: &mut u64,
        bulk_lag: usize,
        out: &mut [f32; BLOCK_LEN],
    ) -> ReadBlockStatus {
        let Ok(s) = self.state.lock() else {
            return ReadBlockStatus {
                has_block: false,
                gen_changed: false,
                reanchored: false,
            };
        };
        let oldest = s.total_written.saturating_sub(s.hist.len() as u64);
        let gen_changed = *read_gen != s.generation;
        let reanchored =
            !gen_changed && *read_pos != 0 && (*read_pos < oldest || *read_pos > s.total_written);
        if gen_changed || *read_pos == 0 || reanchored {
            let eff_lag = if gen_changed { 0 } else { bulk_lag };
            *read_gen = s.generation;
            *read_pos = s
                .total_written
                .saturating_sub((eff_lag + BLOCK_LEN) as u64)
                .max(oldest);
        }
        if *read_pos + BLOCK_LEN as u64 > s.total_written {
            return ReadBlockStatus {
                has_block: false,
                gen_changed,
                reanchored,
            };
        }
        let start = (*read_pos - oldest) as usize;
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = s.hist[start + i];
        }
        *read_pos += BLOCK_LEN as u64;
        ReadBlockStatus {
            has_block: true,
            gen_changed,
            reanchored,
        }
    }

    /// Copy the current history snapshot for coarse lag estimation and return `total_written`.
    fn snapshot_history(&self, out: &mut Vec<f32>) -> u64 {
        out.clear();
        if let Ok(s) = self.state.lock() {
            out.extend(s.hist.iter().copied());
            s.total_written
        } else {
            0
        }
    }
}

/// Partitioned Block Frequency-Domain Adaptive Filter (PBFDAF) for 48 kHz mono AEC.
pub struct PbfdafAec {
    fft_fwd: Arc<dyn Fft<f32>>,
    fft_inv: Arc<dyn Fft<f32>>,
    x_prev: [f32; BLOCK_LEN],
    x_freq: Vec<[Complex<f32>; FFT_LEN]>,
    weights: Vec<[Complex<f32>; FFT_LEN]>,
    power_est: [f32; FFT_LEN],
    part_energy: [f32; PARTITIONS],
    head: usize,
    mic_accum: Vec<f32>,
    out_ready: VecDeque<f32>,
    mic_hist: VecDeque<f32>,
    ref_scratch: Vec<f32>,
    ref_lp_scratch: Vec<f32>,
    bulk_lag: usize,
    pending_lag: Option<(usize, u8)>,
    ref_read_pos: u64,
    ref_gen: u64,
    blocks_since_lag_est: u32,
    divergent_blocks: u8,
    constrain_cursor: usize,
}

impl PbfdafAec {
    pub fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fft_fwd = planner.plan_fft_forward(FFT_LEN);
        let fft_inv = planner.plan_fft_inverse(FFT_LEN);
        let mut out_ready = VecDeque::with_capacity(BLOCK_LEN * 3);
        out_ready.resize(BLOCK_LEN, 0.0);
        Self {
            fft_fwd,
            fft_inv,
            x_prev: [0.0; BLOCK_LEN],
            x_freq: vec![[Complex::new(0.0, 0.0); FFT_LEN]; PARTITIONS],
            weights: vec![[Complex::new(0.0, 0.0); FFT_LEN]; PARTITIONS],
            power_est: [1e-4; FFT_LEN],
            part_energy: [0.0; PARTITIONS],
            head: usize::default(),
            mic_accum: Vec::with_capacity(BLOCK_LEN * 2),
            out_ready,
            mic_hist: VecDeque::with_capacity(LAG_EST_WINDOW + BLOCK_LEN),
            ref_scratch: Vec::with_capacity(REF_HIST_LEN),
            ref_lp_scratch: Vec::with_capacity(REF_HIST_LEN / 8),
            bulk_lag: 0,
            pending_lag: None,
            ref_read_pos: 0,
            ref_gen: 0,
            blocks_since_lag_est: 0,
            divergent_blocks: 0,
            constrain_cursor: 0,
        }
    }

    pub fn reset(&mut self) {
        self.reset_weights();
        self.ref_read_pos = 0;
        self.divergent_blocks = 0;
        self.pending_lag = None;
        self.bulk_lag = 0;
        self.mic_hist.clear();
        self.blocks_since_lag_est = 0;
    }

    /// Estimate coarse speaker-to-mic bulk lag (in samples) via 8x boxcar-averaged
    /// anti-aliased cross-correlation with 2-hit hysteresis.
    fn update_coarse_lag(&mut self, reference: &AecReference) {
        if self.mic_hist.len() < LAG_EST_WINDOW {
            return;
        }
        let ref_total_written = reference.snapshot_history(&mut self.ref_scratch);
        let ref_len = self.ref_scratch.len();
        if ref_len < LAG_EST_WINDOW + 512 {
            return;
        }

        const DECIM: usize = 8;
        const WIN_DECIM: usize = LAG_EST_WINDOW / DECIM; // 256

        let mic_slice_start = self.mic_hist.len() - LAG_EST_WINDOW;
        let mut mic_lp = [0.0f32; WIN_DECIM];
        let mut mic_energy = 0.0f32;
        for (k, slot) in mic_lp.iter_mut().enumerate() {
            let base = mic_slice_start + k * DECIM;
            let mut sum = 0.0f32;
            for j in 0..DECIM {
                sum += self.mic_hist[base + j];
            }
            let avg = sum * (1.0 / DECIM as f32);
            *slot = avg;
            mic_energy += avg * avg;
        }
        if mic_energy < 1e-4 {
            self.pending_lag = None;
            return;
        }

        // Align decimated far-end blocks to the end of `ref_scratch` so lags are exact
        // multiples of 8 relative to the newest reference sample.
        let ref_offset = ref_len % DECIM;
        let ref_blocks = (ref_len - ref_offset) / DECIM;
        if ref_blocks < WIN_DECIM {
            return;
        }
        self.ref_lp_scratch.clear();
        for k in 0..ref_blocks {
            let base = ref_offset + k * DECIM;
            let sum: f32 = self.ref_scratch[base..base + DECIM].iter().sum();
            self.ref_lp_scratch.push(sum * (1.0 / DECIM as f32));
        }

        let max_lag = (ref_len - LAG_EST_WINDOW).min(REF_HIST_LEN - BLOCK_LEN);
        let max_lag_blocks = (max_lag / DECIM).min(ref_blocks - WIN_DECIM);
        let mut best_lag = self.bulk_lag.min(max_lag);
        let mut best_score = 0.0f32;

        for lag_b in 0..=max_lag_blocks {
            let ref_end_b = ref_blocks - lag_b;
            let ref_start_b = ref_end_b - WIN_DECIM;
            let far_slice = &self.ref_lp_scratch[ref_start_b..ref_end_b];
            let mut dot = 0.0f32;
            let mut far_e = 0.0f32;
            for i in 0..WIN_DECIM {
                let m = mic_lp[i];
                let r = far_slice[i];
                dot += m * r;
                far_e += r * r;
            }
            if far_e > 1e-4 {
                let norm_corr = dot.abs() / (mic_energy * far_e).sqrt();
                if norm_corr > best_score {
                    best_score = norm_corr;
                    best_lag = lag_b * DECIM;
                }
            }
        }

        let current_lag = if self.ref_read_pos > 0 {
            ref_total_written
                .saturating_sub(self.ref_read_pos)
                .saturating_sub(BLOCK_LEN as u64) as usize
        } else {
            self.bulk_lag.saturating_sub(CAUSAL_LAG_MARGIN)
        };
        let target_read_lag = best_lag.saturating_sub(CAUSAL_LAG_MARGIN);
        if best_score > 0.40 && target_read_lag.abs_diff(current_lag) > BLOCK_LEN / 2 {
            let confirmed = match self.pending_lag {
                Some((prev_lag, count)) if best_lag.abs_diff(prev_lag) <= BLOCK_LEN / 4 => {
                    let next = count.saturating_add(1);
                    if next >= 2 {
                        true
                    } else {
                        self.pending_lag = Some((best_lag, next));
                        false
                    }
                }
                _ => {
                    self.pending_lag = Some((best_lag, 1));
                    false
                }
            };
            if confirmed {
                self.bulk_lag = best_lag;
                self.ref_read_pos = 0;
                self.reset_weights();
                self.divergent_blocks = 0;
                self.pending_lag = None;
            }
        } else {
            self.pending_lag = None;
        }
    }

    /// Process a chunk of interleaved stereo `f32le` mic bytes in-place with exact 1:1
    /// frame count preservation from the very first callback (512-sample pre-seeded latency).
    pub fn process_stereo_f32le(&mut self, bytes: &mut [u8], reference: &AecReference) {
        let frame_count = bytes.len() / 8;
        if frame_count == 0 {
            return;
        }

        for frame in bytes.as_chunks::<8>().0 {
            let l_raw = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
            let r_raw = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
            let l = if l_raw.is_finite() { l_raw } else { 0.0 };
            let r = if r_raw.is_finite() { r_raw } else { 0.0 };
            self.mic_accum.push(0.5 * (l + r));
        }

        while self.mic_accum.len() >= BLOCK_LEN {
            let mut d = [0.0f32; BLOCK_LEN];
            d.copy_from_slice(&self.mic_accum[..BLOCK_LEN]);
            self.mic_accum.drain(..BLOCK_LEN);

            self.mic_hist.extend(d);
            if self.mic_hist.len() > LAG_EST_WINDOW {
                let drop_n = self.mic_hist.len() - LAG_EST_WINDOW;
                self.mic_hist.drain(..drop_n);
            }

            self.blocks_since_lag_est = self.blocks_since_lag_est.wrapping_add(1);
            if self.blocks_since_lag_est >= 47 {
                self.blocks_since_lag_est = 0;
                self.update_coarse_lag(reference);
            }

            let mut x_cur = [0.0f32; BLOCK_LEN];
            let status = reference.read_contiguous_block(
                &mut self.ref_read_pos,
                &mut self.ref_gen,
                self.bulk_lag.saturating_sub(CAUSAL_LAG_MARGIN),
                &mut x_cur,
            );
            if status.gen_changed || status.reanchored {
                self.reset_weights();
                self.x_prev = [0.0; BLOCK_LEN];
                self.divergent_blocks = 0;
            }
            if status.gen_changed {
                self.bulk_lag = 0;
                self.pending_lag = None;
                self.mic_hist.clear();
                self.blocks_since_lag_est = 0;
            }
            if status.has_block {
                let mut e = [0.0f32; BLOCK_LEN];
                self.process_block(&d, &x_cur, &mut e);
                self.out_ready.extend(e);
            } else {
                self.out_ready.extend(d);
            }
        }

        for frame in bytes.as_chunks_mut::<8>().0 {
            let s = self.out_ready.pop_front().unwrap_or(0.0);
            let clamped = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let b = clamped.to_le_bytes();
            frame[0..4].copy_from_slice(&b);
            frame[4..8].copy_from_slice(&b);
        }
    }

    pub fn process_block(
        &mut self,
        mic: &[f32; BLOCK_LEN],
        far: &[f32; BLOCK_LEN],
        out: &mut [f32; BLOCK_LEN],
    ) {
        // Guard against NaN/Inf inputs.
        if mic.iter().any(|v| !v.is_finite()) || far.iter().any(|v| !v.is_finite()) {
            self.reset_weights();
            for i in 0..BLOCK_LEN {
                out[i] = if mic[i].is_finite() { mic[i] } else { 0.0 };
            }
            self.x_prev = [0.0; BLOCK_LEN];
            return;
        }

        // 1. Build 1024-sample overlap-save far-end frame and FFT.
        let mut x_td = [Complex::new(0.0f32, 0.0f32); FFT_LEN];
        for i in 0..BLOCK_LEN {
            x_td[i].re = self.x_prev[i];
            x_td[i + BLOCK_LEN].re = far[i];
        }
        self.x_prev = *far;
        self.fft_fwd.process(&mut x_td);

        self.head = if self.head == 0 {
            PARTITIONS - 1
        } else {
            self.head - 1
        };
        self.x_freq[self.head] = x_td;

        // 2. Frequency-domain convolution across all partitions.
        let mut y_fd = [Complex::new(0.0f32, 0.0f32); FFT_LEN];
        for p in 0..PARTITIONS {
            let idx = (self.head + p) % PARTITIONS;
            let xf = &self.x_freq[idx];
            let wf = &self.weights[p];
            for k in 0..FFT_LEN {
                y_fd[k] += xf[k] * wf[k];
            }
        }
        self.fft_inv.process(&mut y_fd);

        let inv_n = 1.0 / (FFT_LEN as f32);
        let mut in_energy = 0.0f32;
        let mut out_energy = 0.0f32;
        let mut far_energy = 0.0f32;

        for i in 0..BLOCK_LEN {
            let y_est = y_fd[i + BLOCK_LEN].re * inv_n;
            let e = mic[i] - y_est;
            out[i] = e;
            in_energy += mic[i] * mic[i];
            out_energy += e * e;
            far_energy += far[i] * far[i];
        }
        self.part_energy[self.head] = far_energy;

        // 3. Divergence guard: bypass immediately on NaN/Inf or spikes, and reset
        // weights only after 3 consecutive divergent blocks so early convergence isn't wiped.
        if out.iter().any(|v| !v.is_finite()) {
            self.reset_weights();
            self.divergent_blocks = 0;
            *out = *mic;
            return;
        }
        if out_energy > in_energy * 1.5 + 1e-4 {
            self.divergent_blocks = self.divergent_blocks.saturating_add(1);
            *out = *mic;
            if self.divergent_blocks >= 3 {
                self.reset_weights();
                self.divergent_blocks = 0;
            }
            return;
        }
        self.divergent_blocks = 0;

        // 4. Update smoothed far-end power spectrum and compute double-talk-aware step size.
        for (k, x_bin) in x_td.iter().enumerate() {
            let p_cur = x_bin.norm_sqr();
            self.power_est[k] = 0.9 * self.power_est[k] + 0.1 * p_cur;
        }

        let ref_energy = self.part_energy.iter().copied().fold(0.0f32, f32::max);
        let mu = if ref_energy < 1e-7 {
            0.0
        } else if in_energy > ref_energy * 1.5 {
            // Double-talk / near-end speech dominant: slow adaptation to protect voice.
            0.05
        } else {
            0.5
        };

        if mu == 0.0 {
            return;
        }

        // 5. Overlap-save error FFT ([0; 512], e[0..512]) and weight update.
        let mut e_fd = [Complex::new(0.0f32, 0.0f32); FFT_LEN];
        for i in 0..BLOCK_LEN {
            e_fd[i + BLOCK_LEN].re = out[i];
        }
        self.fft_fwd.process(&mut e_fd);

        let part_scale = PARTITIONS as f32;
        for p in 0..PARTITIONS {
            let idx = (self.head + p) % PARTITIONS;
            let xf = &self.x_freq[idx];
            let wf = &mut self.weights[p];
            for k in 0..FFT_LEN {
                let p_part = xf[k].norm_sqr();
                let norm = self.power_est[k].max(0.5 * p_part) * part_scale + 1e-4;
                wf[k] += (xf[k].conj() * e_fd[k]) * (mu / norm);
            }
        }

        // 6. Round-robin gradient constraint on 2 partitions per block (~8x fewer FFTs)
        // to keep each partition's impulse response causal (<= BLOCK_LEN taps).
        for _ in 0..2 {
            let p = self.constrain_cursor % PARTITIONS;
            self.constrain_cursor = (self.constrain_cursor + 1) % PARTITIONS;
            let wf = &mut self.weights[p];
            self.fft_inv.process(wf);
            for sample in wf.iter_mut().take(BLOCK_LEN) {
                *sample = Complex::new(sample.re * inv_n, 0.0);
            }
            for sample in wf.iter_mut().skip(BLOCK_LEN) {
                *sample = Complex::new(0.0, 0.0);
            }
            self.fft_fwd.process(wf);
        }
    }

    fn reset_weights(&mut self) {
        for w in &mut self.weights {
            *w = [Complex::new(0.0, 0.0); FFT_LEN];
        }
        for xf in &mut self.x_freq {
            *xf = [Complex::new(0.0, 0.0); FFT_LEN];
        }
        self.x_prev = [0.0; BLOCK_LEN];
        self.power_est = [1e-4; FFT_LEN];
        self.part_energy = [0.0; PARTITIONS];
        self.constrain_cursor = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aec_reduces_delayed_echo_by_over_15db() {
        let mut aec = PbfdafAec::new();
        // Deterministic pseudo-random far-end signal.
        let total = 48_000 * 2; // 2 seconds
        let mut far = vec![0.0f32; total];
        let mut seed: u32 = 0x1234_5678;
        for s in &mut far {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let r = ((seed >> 16) as f32 / 32768.0) - 1.0;
            *s = r * 0.4;
        }

        // Simulated speaker-to-mic room path: 800-sample delay + 2-tap reflection.
        let delay = 800usize;
        let mut mic = vec![0.0f32; total];
        for i in (delay + 1)..total {
            mic[i] = 0.55 * far[i - delay] + 0.15 * far[i - delay - 1];
        }

        let mut echo_energy_late = 0.0f64;
        let mut out_energy_late = 0.0f64;
        let half = total / 2;

        for pos in (0..total).step_by(BLOCK_LEN) {
            if pos + BLOCK_LEN > total {
                break;
            }
            let d: [f32; BLOCK_LEN] = mic[pos..pos + BLOCK_LEN].try_into().unwrap();
            let x: [f32; BLOCK_LEN] = far[pos..pos + BLOCK_LEN].try_into().unwrap();
            let mut out = [0.0f32; BLOCK_LEN];
            aec.process_block(&d, &x, &mut out);

            if pos >= half {
                for i in 0..BLOCK_LEN {
                    echo_energy_late += (d[i] as f64) * (d[i] as f64);
                    out_energy_late += (out[i] as f64) * (out[i] as f64);
                }
            }
        }

        let reduction_db = 10.0 * (echo_energy_late / out_energy_late.max(1e-12)).log10();
        assert!(
            reduction_db > 15.0,
            "expected >15 dB echo reduction, got {reduction_db:.2} dB"
        );
    }

    #[test]
    fn aec_handles_silence_and_nan_without_diverging() {
        let mut aec = PbfdafAec::new();
        let silence = [0.0f32; BLOCK_LEN];
        let mut nan_mic = [0.0f32; BLOCK_LEN];
        nan_mic[10] = f32::NAN;
        let mut out = [0.0f32; BLOCK_LEN];

        aec.process_block(&silence, &silence, &mut out);
        assert!(out.iter().all(|v| v.is_finite() && *v == 0.0));

        aec.process_block(&nan_mic, &silence, &mut out);
        assert!(out.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn process_stereo_f32le_preserves_480_frame_count_without_startup_duplication() {
        let mut aec = PbfdafAec::new();
        let ref_buf = AecReference::new();

        // Feed 10 callbacks of 480 frames each (4,800 frames total) with an impulse at frame 100.
        let mut collected = Vec::new();
        for cb in 0..10usize {
            let mut chunk = vec![0u8; 480 * 8];
            let mut ref_chunk = vec![0u8; 480 * 8];
            for f in 0..480usize {
                let global_f = cb * 480 + f;
                let val = if global_f == 100 { 0.8f32 } else { 0.0f32 };
                let b = val.to_le_bytes();
                chunk[f * 8..f * 8 + 4].copy_from_slice(&b);
                chunk[f * 8 + 4..f * 8 + 8].copy_from_slice(&b);
                // Silent reference so impulse passes through unchanged after the 512-sample latency.
                let zb = 0.0f32.to_le_bytes();
                ref_chunk[f * 8..f * 8 + 4].copy_from_slice(&zb);
                ref_chunk[f * 8 + 4..f * 8 + 8].copy_from_slice(&zb);
            }
            ref_buf.push_stereo_f32le(&ref_chunk);
            aec.process_stereo_f32le(&mut chunk, &ref_buf);
            assert_eq!(chunk.len(), 480 * 8);
            for f in 0..480usize {
                let s = f32::from_le_bytes([
                    chunk[f * 8],
                    chunk[f * 8 + 1],
                    chunk[f * 8 + 2],
                    chunk[f * 8 + 3],
                ]);
                collected.push(s);
            }
        }

        assert_eq!(collected.len(), 4800);
        // Pre-seeded 512-sample latency shifts frame 100 to index 612, with zero duplicate impulses.
        let nonzero: Vec<(usize, f32)> = collected
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, v)| v.abs() > 0.1)
            .collect();
        assert_eq!(nonzero.len(), 1, "expected single impulse, got {nonzero:?}");
        assert_eq!(nonzero[0].0, 100 + BLOCK_LEN);
    }

    #[test]
    fn contiguous_reference_reads_advance_without_repeating_blocks() {
        let ref_buf = AecReference::new();
        let mut far_bytes = vec![0u8; 2048 * 8];
        for f in 0..2048usize {
            let val = ((f / BLOCK_LEN) + 1) as f32 * 0.1;
            let b = val.to_le_bytes();
            far_bytes[f * 8..f * 8 + 4].copy_from_slice(&b);
            far_bytes[f * 8 + 4..f * 8 + 8].copy_from_slice(&b);
        }
        ref_buf.push_stereo_f32le(&far_bytes);

        let mut b1 = [0.0f32; BLOCK_LEN];
        let mut b2 = [0.0f32; BLOCK_LEN];
        let mut aec = PbfdafAec::new();
        let mut chunk1 = vec![0u8; 1024 * 8];
        let mut chunk2 = vec![0u8; 1024 * 8];

        aec.process_stereo_f32le(&mut chunk1, &ref_buf);
        let pos1 = aec.ref_read_pos;
        aec.process_stereo_f32le(&mut chunk2, &ref_buf);
        let pos2 = aec.ref_read_pos;

        // First call anchors to total_written - 512 = 1536, reads [1536..2048] -> pos1 = 2048
        // (second block waits because total_written == 2048). Now push 1024 more frames:
        let mut more_far = vec![0u8; 1024 * 8];
        for f in 0..1024usize {
            let val = 0.5f32;
            let b = val.to_le_bytes();
            more_far[f * 8..f * 8 + 4].copy_from_slice(&b);
            more_far[f * 8 + 4..f * 8 + 8].copy_from_slice(&b);
        }
        ref_buf.push_stereo_f32le(&more_far);

        let mut chunk3 = vec![0u8; 1024 * 8];
        aec.process_stereo_f32le(&mut chunk3, &ref_buf);
        let pos3 = aec.ref_read_pos;
        assert_eq!(pos1, 2048);
        assert_eq!(pos2, 2048);
        assert_eq!(pos3, 3072);

        // Also verify read_contiguous_block reads two distinct, contiguous 512-sample blocks.
        let mut rp = 1024u64;
        let mut rg = 0u64;
        assert!(
            ref_buf
                .read_contiguous_block(&mut rp, &mut rg, 0, &mut b1)
                .has_block
        );
        assert!(
            ref_buf
                .read_contiguous_block(&mut rp, &mut rg, 0, &mut b2)
                .has_block
        );
        assert_eq!(rp, 2048);
        assert!((b1[0] - 0.3).abs() < 1e-6);
        assert!((b2[0] - 0.4).abs() < 1e-6);
    }

    #[test]
    fn clear_reanchors_immediately_when_read_pos_below_hist_len_and_resets_weights() {
        let ref_buf = AecReference::new();
        let mut aec = PbfdafAec::new();

        // Feed 2048 frames (< REF_HIST_LEN = 16384) so ref_read_pos < REF_HIST_LEN.
        let mut far = vec![0u8; 2048 * 8];
        for f in 0..2048usize {
            let b = 0.25f32.to_le_bytes();
            far[f * 8..f * 8 + 4].copy_from_slice(&b);
            far[f * 8 + 4..f * 8 + 8].copy_from_slice(&b);
        }
        ref_buf.push_stereo_f32le(&far);

        let mut mic = vec![0u8; 2048 * 8];
        for f in 0..2048usize {
            let b = 0.125f32.to_le_bytes();
            mic[f * 8..f * 8 + 4].copy_from_slice(&b);
            mic[f * 8 + 4..f * 8 + 8].copy_from_slice(&b);
        }
        aec.process_stereo_f32le(&mut mic, &ref_buf);
        assert!(aec.ref_read_pos < REF_HIST_LEN as u64);
        assert!(aec.ref_read_pos > 0);
        // Set sentinel weight and power_est to confirm reset_weights() runs on generation change.
        aec.weights[0][0] = Complex::new(42.0, -7.0);
        aec.power_est[0] = 99.0;

        ref_buf.clear();

        // Directly verify read_contiguous_block re-anchors when read_pos < REF_HIST_LEN.
        let mut rp = 1024u64;
        let mut rg = 0u64;
        let mut blk = [0.0f32; BLOCK_LEN];
        let st_empty = ref_buf.read_contiguous_block(&mut rp, &mut rg, 0, &mut blk);
        assert!(!st_empty.has_block);
        assert!(st_empty.gen_changed);
        assert_eq!(rp, 0);
        assert_eq!(rg, 1);

        // Push just 512 silent frames after clear(); PbfdafAec must re-anchor immediately and reset weights.
        let new_far = vec![0u8; BLOCK_LEN * 8];
        ref_buf.push_stereo_f32le(&new_far);

        let mut mic2 = vec![0u8; BLOCK_LEN * 8];
        aec.process_stereo_f32le(&mut mic2, &ref_buf);
        assert_eq!(aec.ref_gen, 1);
        assert_eq!(aec.ref_read_pos, BLOCK_LEN as u64);
        assert_eq!(aec.weights[0][0], Complex::new(0.0, 0.0));
        assert!((aec.power_est[0] - 0.9e-4).abs() < 1e-9);
    }

    fn assert_coarse_lag_reduces_echo_over_12db(delay: usize, hf_gain: f32, lf_gain: f32) {
        let mut aec = PbfdafAec::new();
        let ref_buf = AecReference::new();

        // 4 seconds at 48 kHz with broadband + high-frequency content, delayed by `delay` samples.
        let total = 48_000 * 4;
        let mut far = vec![0.0f32; total];
        let mut seed: u32 = 0xCAFE_BABE;
        for (i, s) in far.iter_mut().enumerate() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = ((seed >> 16) as f32 / 32768.0) - 1.0;
            // Mix broadband noise with a 3.5 kHz tone (>3 kHz alias boundary) and low-mid body.
            let hf = (2.0 * std::f32::consts::PI * 3500.0 * i as f32 / 48_000.0).sin();
            let lf = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
            *s = 0.25 * noise + hf_gain * hf + lf_gain * lf;
        }

        let mut mic = vec![0.0f32; total];
        for i in delay..total {
            mic[i] = 0.6 * far[i - delay];
        }

        let mut echo_e = 0.0f64;
        let mut out_e = 0.0f64;
        let eval_start = 48_000 * 3;
        let step = 480usize;
        for pos in (0..total).step_by(step) {
            if pos + step > total {
                break;
            }
            let mut far_bytes = vec![0u8; step * 8];
            let mut mic_bytes = vec![0u8; step * 8];
            for f in 0..step {
                let fb = far[pos + f].to_le_bytes();
                far_bytes[f * 8..f * 8 + 4].copy_from_slice(&fb);
                far_bytes[f * 8 + 4..f * 8 + 8].copy_from_slice(&fb);
                let mb = mic[pos + f].to_le_bytes();
                mic_bytes[f * 8..f * 8 + 4].copy_from_slice(&mb);
                mic_bytes[f * 8 + 4..f * 8 + 8].copy_from_slice(&mb);
            }
            ref_buf.push_stereo_f32le(&far_bytes);
            aec.process_stereo_f32le(&mut mic_bytes, &ref_buf);

            if pos >= eval_start {
                for f in 0..step {
                    let m = mic[pos + f] as f64;
                    let o = f32::from_le_bytes([
                        mic_bytes[f * 8],
                        mic_bytes[f * 8 + 1],
                        mic_bytes[f * 8 + 2],
                        mic_bytes[f * 8 + 3],
                    ]) as f64;
                    echo_e += m * m;
                    out_e += o * o;
                }
            }
        }

        // `mic_accum` retains 0..BLOCK_LEN-1 trailing samples from the callback, so the
        // measured lag relative to `total_written` is `delay + remainder` in [delay, delay + BLOCK_LEN).
        assert!(
            aec.bulk_lag >= delay.saturating_sub(16) && aec.bulk_lag <= delay + BLOCK_LEN,
            "expected bulk_lag in [{}, {}], got {}",
            delay.saturating_sub(16),
            delay + BLOCK_LEN,
            aec.bulk_lag
        );
        let reduction_db = 10.0 * (echo_e / out_e.max(1e-12)).log10();
        assert!(
            reduction_db > 12.0,
            "expected >12 dB echo reduction at delay {delay}, got {reduction_db:.2} dB"
        );
    }

    #[test]
    fn coarse_lag_detects_2400_sample_delay_and_reduces_echo_over_12db() {
        assert_coarse_lag_reduces_echo_over_12db(2400, 0.15, 0.2);
    }

    #[test]
    fn coarse_lag_handles_non_multiple_of_8_delay_2404_with_causal_margin() {
        assert_coarse_lag_reduces_echo_over_12db(2404, 0.05, 0.1);
    }

    #[test]
    fn single_spurious_correlation_frame_does_not_wipe_converged_weights() {
        let mut aec = PbfdafAec::new();
        let ref_buf = AecReference::new();

        // Populate reference history with >= LAG_EST_WINDOW + 512 samples of a broadband signal.
        let hist_len = 4096usize;
        let mut sig = vec![0.0f32; hist_len];
        let mut seed: u32 = 0x9E37_79B9;
        for s in &mut sig {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *s = (((seed >> 16) as f32 / 32768.0) - 1.0) * 0.35;
        }
        let mut far_bytes = vec![0u8; hist_len * 8];
        for f in 0..hist_len {
            let b = sig[f].to_le_bytes();
            far_bytes[f * 8..f * 8 + 4].copy_from_slice(&b);
            far_bytes[f * 8 + 4..f * 8 + 8].copy_from_slice(&b);
        }
        ref_buf.push_stereo_f32le(&far_bytes);

        // Mark non-zero converged weights at bulk_lag = 0.
        aec.bulk_lag = 0;
        aec.weights[0][1] = Complex::new(0.42, -0.17);

        // Single spurious mic_hist window matching lag 1600 (> BLOCK_LEN/2 away).
        aec.mic_hist.clear();
        aec.mic_hist.extend(
            sig[hist_len - 1600 - LAG_EST_WINDOW..hist_len - 1600]
                .iter()
                .copied(),
        );
        aec.update_coarse_lag(&ref_buf);

        assert_eq!(aec.bulk_lag, 0);
        assert!(aec.pending_lag.is_some());
        assert_eq!(aec.weights[0][1], Complex::new(0.42, -0.17));

        // Next frame returns to uncorrelated / low-energy mic input -> hysteresis clears, weights preserved.
        aec.mic_hist.clear();
        aec.mic_hist
            .extend(std::iter::repeat_n(0.0f32, LAG_EST_WINDOW));
        aec.update_coarse_lag(&ref_buf);

        assert_eq!(aec.bulk_lag, 0);
        assert_eq!(aec.pending_lag, None);
        assert_eq!(aec.weights[0][1], Complex::new(0.42, -0.17));
    }

    #[test]
    fn reset_clears_lag_history_and_weights() {
        let mut aec = PbfdafAec::new();
        aec.weights[0][1] = Complex::new(0.5, -0.25);
        aec.ref_read_pos = 12345;
        aec.divergent_blocks = 4;
        aec.pending_lag = Some((400, 1));
        aec.bulk_lag = 800;
        aec.mic_hist.extend([0.1, 0.2, 0.3]);
        aec.blocks_since_lag_est = 42;

        aec.reset();

        assert_eq!(aec.weights[0][1], Complex::new(0.0, 0.0));
        assert_eq!(aec.ref_read_pos, 0);
        assert_eq!(aec.divergent_blocks, 0);
        assert_eq!(aec.pending_lag, None);
        assert_eq!(aec.bulk_lag, 0);
        assert!(aec.mic_hist.is_empty());
        assert_eq!(aec.blocks_since_lag_est, 0);
    }

    #[test]
    fn overflow_reanchor_resets_weights_and_drift_triggers_reanchor_with_same_bulk_lag() {
        // 1) Ring-buffer overflow sets reanchored == true and resets PbfdafAec weights.
        let mut aec = PbfdafAec::new();
        let ref_buf = AecReference::new();
        let block = vec![0u8; BLOCK_LEN * 8];
        ref_buf.push_stereo_f32le(&block);

        let mut mic_bytes = vec![0u8; BLOCK_LEN * 8];
        aec.process_stereo_f32le(&mut mic_bytes, &ref_buf);
        aec.weights[0][1] = Complex::new(0.75, -0.25);
        aec.x_prev.fill(0.5);
        aec.divergent_blocks = 2;

        // Overflow REF_HIST_LEN so previous ref_read_pos < oldest.
        let overflow_bytes = vec![0u8; (REF_HIST_LEN + BLOCK_LEN * 2) * 8];
        ref_buf.push_stereo_f32le(&overflow_bytes);

        let mut x_cur = [0.0f32; BLOCK_LEN];
        let mut probe_pos = aec.ref_read_pos;
        let mut probe_gen = aec.ref_gen;
        let status =
            ref_buf.read_contiguous_block(&mut probe_pos, &mut probe_gen, aec.bulk_lag, &mut x_cur);
        assert!(status.has_block);
        assert!(!status.gen_changed);
        assert!(status.reanchored);

        aec.process_stereo_f32le(&mut mic_bytes, &ref_buf);
        assert_eq!(aec.weights[0][1], Complex::new(0.0, 0.0));
        assert_eq!(aec.x_prev, [0.0; BLOCK_LEN]);
        assert_eq!(aec.divergent_blocks, 0);

        // 2) Drift: ref_read_pos lags behind total_written even though best_lag == bulk_lag.
        let mut drift_aec = PbfdafAec::new();
        let drift_ref = AecReference::new();
        let hist_len = 8192usize;
        let mut sig = vec![0.0f32; hist_len];
        let mut seed: u32 = 0x1234_5678;
        for s in &mut sig {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *s = (((seed >> 16) as f32 / 32768.0) - 1.0) * 0.35;
        }
        let mut far_bytes = vec![0u8; hist_len * 8];
        for f in 0..hist_len {
            let b = sig[f].to_le_bytes();
            far_bytes[f * 8..f * 8 + 4].copy_from_slice(&b);
            far_bytes[f * 8 + 4..f * 8 + 8].copy_from_slice(&b);
        }
        drift_ref.push_stereo_f32le(&far_bytes);

        // bulk_lag is already 0, best_lag is 0, but ref_read_pos drifted > BLOCK_LEN/2 behind.
        drift_aec.bulk_lag = 0;
        drift_aec.ref_read_pos = (hist_len - 2048) as u64;
        drift_aec.weights[0][1] = Complex::new(0.5, 0.25);
        drift_aec.mic_hist.clear();
        drift_aec
            .mic_hist
            .extend(sig[hist_len - LAG_EST_WINDOW..hist_len].iter().copied());

        // 2-hit hysteresis confirmation.
        drift_aec.update_coarse_lag(&drift_ref);
        assert_eq!(drift_aec.ref_read_pos, (hist_len - 2048) as u64);
        drift_aec.update_coarse_lag(&drift_ref);
        assert_eq!(drift_aec.bulk_lag, 0);
        assert_eq!(drift_aec.ref_read_pos, 0);
        assert_eq!(drift_aec.weights[0][1], Complex::new(0.0, 0.0));
    }

    #[test]
    fn gen_changed_clears_bulk_lag_pending_lag_and_mic_hist() {
        let mut aec = PbfdafAec::new();
        let ref_buf = AecReference::new();
        aec.bulk_lag = 1024;
        aec.pending_lag = Some((512, 1));
        aec.blocks_since_lag_est = 20;

        let mut mic_bytes = vec![0u8; BLOCK_LEN * 8];
        aec.process_stereo_f32le(&mut mic_bytes, &ref_buf);
        assert!(!aec.mic_hist.is_empty());

        ref_buf.clear();
        let mut ref_bytes = Vec::with_capacity(4096 * 8);
        for _ in 0..4096 {
            ref_bytes.extend_from_slice(&0.1f32.to_le_bytes());
            ref_bytes.extend_from_slice(&0.1f32.to_le_bytes());
        }
        ref_buf.push_stereo_f32le(&ref_bytes);
        aec.process_stereo_f32le(&mut mic_bytes, &ref_buf);

        assert_eq!(aec.bulk_lag, 0);
        assert_eq!(aec.pending_lag, None);
        assert!(aec.mic_hist.is_empty());
        assert_eq!(aec.blocks_since_lag_est, 0);
        assert_eq!(aec.ref_read_pos, 4096);
    }

    #[test]
    fn gen_changed_ignores_stale_bulk_lag_when_anchoring_read_pos() {
        let ref_buf = AecReference::new();
        let mut read_pos = 0u64;
        let mut read_gen = 0u64;
        let mut out = [0.0f32; BLOCK_LEN];

        let mut bytes = Vec::with_capacity(BLOCK_LEN * 4 * 8);
        for _ in 0..(BLOCK_LEN * 4) {
            bytes.extend_from_slice(&0.25f32.to_le_bytes());
            bytes.extend_from_slice(&0.25f32.to_le_bytes());
        }
        ref_buf.push_stereo_f32le(&bytes);
        let st1 = ref_buf.read_contiguous_block(&mut read_pos, &mut read_gen, 0, &mut out);
        assert!(st1.has_block);

        ref_buf.clear();
        ref_buf.push_stereo_f32le(&bytes);
        let st2 = ref_buf.read_contiguous_block(&mut read_pos, &mut read_gen, 960, &mut out);
        assert!(st2.gen_changed);
        assert!(st2.has_block);
        assert_eq!(read_pos, (BLOCK_LEN * 4) as u64);
    }

    #[test]
    fn aec_adapts_to_delayed_intermittent_bursts_when_partition_zero_is_silent() {
        let mut aec = PbfdafAec::new();
        let mut seed: u32 = 0x1357_2468;
        let mut burst = [0.0f32; BLOCK_LEN];
        for s in &mut burst {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *s = (((seed >> 16) as f32 / 32768.0) - 1.0) * 0.02;
        }
        let silence = [0.0f32; BLOCK_LEN];
        let mut out = [0.0f32; BLOCK_LEN];

        let mut first_burst_err = 0.0f64;
        let mut last_burst_err = 0.0f64;
        let cycles = 30;
        // Each cycle: 1 active far-end block, then 5 silent far-end blocks; echo arrives at block 3 (1536 samples).
        for c in 0..cycles {
            for b in 0..6 {
                let far = if b == 0 { &burst } else { &silence };
                let mic = if b == 3 {
                    let mut m = [0.0f32; BLOCK_LEN];
                    for i in 0..BLOCK_LEN {
                        m[i] = 0.6 * burst[i];
                    }
                    m
                } else {
                    silence
                };
                aec.process_block(&mic, far, &mut out);
                if b == 3 {
                    let err: f64 = out.iter().map(|&v| (v as f64) * (v as f64)).sum();
                    if c == 0 {
                        first_burst_err = err;
                    } else if c == cycles - 1 {
                        last_burst_err = err;
                    }
                }
            }
        }
        assert!(
            last_burst_err < first_burst_err * 0.1,
            "expected >10dB echo reduction on delayed bursts: first={first_burst_err}, last={last_burst_err}"
        );
    }
}
