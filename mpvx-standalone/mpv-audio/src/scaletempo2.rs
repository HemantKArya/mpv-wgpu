use std::f32::consts::PI;

/// SIMD-accelerated inner product `sum(a[i] * b[i])` for WSOLA cross-correlation.
#[inline]
fn dot_product_f32(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support verified at runtime.
            return unsafe { dot_product_avx2(&a[..n], &b[..n]) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is mandatory on AArch64.
        return unsafe { dot_product_neon(&a[..n], &b[..n]) };
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        dot_product_scalar(&a[..n], &b[..n])
    }
}

#[inline]
#[cfg(not(target_arch = "aarch64"))]
fn dot_product_scalar(a: &[f32], b: &[f32]) -> f32 {
    let mut acc0 = 0.0f32;
    let mut acc1 = 0.0f32;
    let mut acc2 = 0.0f32;
    let mut acc3 = 0.0f32;
    let chunks = a.len() / 4;
    for i in 0..chunks {
        let base = i * 4;
        acc0 += a[base] * b[base];
        acc1 += a[base + 1] * b[base + 1];
        acc2 += a[base + 2] * b[base + 2];
        acc3 += a[base + 3] * b[base + 3];
    }
    let mut sum = (acc0 + acc1) + (acc2 + acc3);
    for i in (chunks * 4)..a.len() {
        sum += a[i] * b[i];
    }
    sum
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn dot_product_avx2(a: &[f32], b: &[f32]) -> f32 {
    use std::arch::x86_64::*;
    let mut acc = _mm256_setzero_ps();
    let chunks = a.len() / 8;
    for i in 0..chunks {
        let va = _mm256_loadu_ps(a.as_ptr().add(i * 8));
        let vb = _mm256_loadu_ps(b.as_ptr().add(i * 8));
        acc = _mm256_add_ps(acc, _mm256_mul_ps(va, vb));
    }
    let mut lanes = [0.0f32; 8];
    _mm256_storeu_ps(lanes.as_mut_ptr(), acc);
    let mut sum: f32 = lanes.iter().sum();
    for i in (chunks * 8)..a.len() {
        sum += a[i] * b[i];
    }
    sum
}

#[cfg(target_arch = "aarch64")]
unsafe fn dot_product_neon(a: &[f32], b: &[f32]) -> f32 {
    use std::arch::aarch64::*;
    let mut acc = vdupq_n_f32(0.0);
    let chunks = a.len() / 4;
    for i in 0..chunks {
        let va = vld1q_f32(a.as_ptr().add(i * 4));
        let vb = vld1q_f32(b.as_ptr().add(i * 4));
        acc = vmlaq_f32(acc, va, vb);
    }
    let mut sum = vaddvq_f32(acc);
    for i in (chunks * 4)..a.len() {
        sum += a[i] * b[i];
    }
    sum
}

/// SIMD-accelerated WSOLA (Waveform Similarity Overlap-Add) time-stretch DSP
/// implementing a drop-in Rust replacement for mpv's `scaletempo2`.
pub struct WsolaProcessor {
    sample_rate: u32,
    channels: usize,
    playback_rate: f64,
    window_frames: usize,
    overlap_frames: usize,
    search_frames: usize,
    hann: Vec<f32>,
    input_fifo: Vec<f32>,
    overlap_tail: Vec<f32>,
    frac_pos: f64,
}

impl WsolaProcessor {
    pub fn new(sample_rate: u32, channels: usize, playback_rate: f64) -> Self {
        let sr = sample_rate.max(8_000);
        let ch = channels.clamp(1, 16);
        let window_frames = ((sr as f64 * 0.024) as usize).max(128) & !1; // ~24ms
        let overlap_frames = window_frames / 2;
        let search_frames = ((sr as f64 * 0.012) as usize).max(32);

        let hann: Vec<f32> = (0..overlap_frames)
            .map(|i| 0.5 * (1.0 - (PI * i as f32 / overlap_frames as f32).cos()))
            .collect();

        Self {
            sample_rate: sr,
            channels: ch,
            playback_rate: playback_rate.clamp(0.25, 4.0),
            window_frames,
            overlap_frames,
            search_frames,
            hann,
            input_fifo: Vec::with_capacity((window_frames + search_frames * 2) * ch),
            overlap_tail: vec![0.0; overlap_frames * ch],
            frac_pos: 0.0,
        }
    }

    pub fn set_rate(&mut self, playback_rate: f64) {
        self.playback_rate = playback_rate.clamp(0.25, 4.0);
    }

    pub fn reset(&mut self) {
        self.input_fifo.clear();
        self.overlap_tail.fill(0.0);
        self.frac_pos = 0.0;
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Process interleaved `f32` input frames and write time-stretched output frames.
    /// Returns the number of output frames written.
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) -> usize {
        if (self.playback_rate - 1.0).abs() < 1e-4 && self.input_fifo.is_empty() {
            let copy_samples = input.len().min(output.len());
            output[..copy_samples].copy_from_slice(&input[..copy_samples]);
            return copy_samples / self.channels;
        }

        self.input_fifo.extend_from_slice(input);
        let ch = self.channels;
        let out_max_frames = output.len() / ch;
        let mut out_frames = 0usize;

        let synth_hop = self.overlap_frames;
        let min_needed = self.window_frames + self.search_frames;

        while (self.input_fifo.len() / ch) >= min_needed && out_frames + synth_hop <= out_max_frames {
            let best_offset = self.find_best_overlap_offset();
            let start_sample = best_offset * ch;

            // Cross-fade overlap_tail with the chosen candidate window using Hann weights.
            for f in 0..synth_hop {
                let w_in = self.hann[f];
                let w_prev = 1.0 - w_in;
                let dst_base = (out_frames + f) * ch;
                let src_base = start_sample + f * ch;
                let tail_base = f * ch;
                for c in 0..ch {
                    output[dst_base + c] =
                        self.overlap_tail[tail_base + c] * w_prev + self.input_fifo[src_base + c] * w_in;
                }
            }

            // Save second half of chosen window as next overlap tail.
            let next_tail_start = start_sample + synth_hop * ch;
            self.overlap_tail
                .copy_from_slice(&self.input_fifo[next_tail_start..next_tail_start + synth_hop * ch]);

            out_frames += synth_hop;

            // Advance input FIFO by analysis hop = synth_hop * playback_rate.
            let adv = synth_hop as f64 * self.playback_rate + self.frac_pos;
            let drop_frames = (adv.floor() as usize).min(self.input_fifo.len() / ch);
            self.frac_pos = adv - drop_frames as f64;
            self.input_fifo.drain(0..drop_frames * ch);
        }

        out_frames
    }

    fn find_best_overlap_offset(&self) -> usize {
        let ch = self.channels;
        let len_samples = self.overlap_frames * ch;
        let ref_energy = dot_product_f32(&self.overlap_tail, &self.overlap_tail).max(1e-12);

        let mut best_delta = 0usize;
        let mut best_score = f32::NEG_INFINITY;

        for delta in 0..self.search_frames {
            let start = delta * ch;
            let cand = &self.input_fifo[start..start + len_samples];
            let corr = dot_product_f32(&self.overlap_tail, cand);
            let cand_energy = dot_product_f32(cand, cand).max(1e-12);
            let ncc = corr / (ref_energy * cand_energy).sqrt();
            if ncc > best_score {
                best_score = ncc;
                best_delta = delta;
            }
        }
        best_delta
    }
}
