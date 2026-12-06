use std::f32::consts::PI;
use wide::f32x4;

#[derive(Copy, Clone, Debug)]
pub struct Scaletempo2Opts {
    pub min_playback_rate: f32,
    pub max_playback_rate: f32,
    pub ola_window_size_ms: f32,
    pub wsola_search_interval_ms: f32,
}

impl Default for Scaletempo2Opts {
    fn default() -> Self {
        Self {
            min_playback_rate: 0.25,
            max_playback_rate: 8.0,
            ola_window_size_ms: 12.0,
            wsola_search_interval_ms: 40.0,
        }
    }
}

#[derive(Copy, Clone)]
struct Interval {
    lo: isize,
    hi: isize,
}

impl Interval {
    #[inline]
    fn contains(self, n: isize) -> bool {
        n >= self.lo && n <= self.hi
    }
}

/// SIMD-accelerated multi-channel dot product for arbitrary planar float slices.
#[inline]
fn dot_product_f32_simd(a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());
    let mut acc = f32x4::ZERO;
    let chunks = a.len() / 4;
    for i in 0..chunks {
        let base = i * 4;
        let va = f32x4::new([a[base], a[base + 1], a[base + 2], a[base + 3]]);
        let vb = f32x4::new([b[base], b[base + 1], b[base + 2], b[base + 3]]);
        acc += va * vb;
    }
    let arr = acc.to_array();
    let mut sum = arr[0] + arr[1] + arr[2] + arr[3];
    for i in (chunks * 4)..a.len() {
        sum += a[i] * b[i];
    }
    sum
}

fn multi_channel_dot_product(
    a: &[Vec<f32>],
    offset_a: usize,
    b: &[Vec<f32>],
    offset_b: usize,
    channels: usize,
    num_frames: usize,
    out: &mut [f32],
) {
    for k in 0..channels {
        out[k] = dot_product_f32_simd(
            &a[k][offset_a..offset_a + num_frames],
            &b[k][offset_b..offset_b + num_frames],
        );
    }
}

#[inline]
fn similarity_measure(dot_ab: f32, energy_a: f32, energy_b: f32) -> f32 {
    const EPSILON: f32 = 1e-12;
    let denom = (energy_a * energy_b).sqrt();
    if denom > EPSILON {
        dot_ab / denom
    } else {
        0.0
    }
}

fn multi_channel_similarity_measure(
    dot_ab: &[f32],
    energy_a: &[f32],
    energy_b: &[f32],
    channels: usize,
) -> f32 {
    let mut sum = 0.0f32;
    for k in 0..channels {
        sum += similarity_measure(dot_ab[k], energy_a[k], energy_b[k]);
    }
    sum
}

fn multi_channel_moving_block_energies(
    input: &[Vec<f32>],
    input_frames: usize,
    channels: usize,
    frames_per_block: usize,
    energy: &mut [f32],
) {
    let num_blocks = input_frames - (frames_per_block - 1);
    for k in 0..channels {
        let ch = &input[k];
        let mut e = 0.0f32;
        for m in 0..frames_per_block {
            e += ch[m] * ch[m];
        }
        energy[k] = e;
        for n in 1..num_blocks {
            let out_s = ch[n - 1];
            let in_s = ch[n - 1 + frames_per_block];
            energy[k + n * channels] =
                (energy[k + (n - 1) * channels] - out_s * out_s + in_s * in_s).max(0.0);
        }
    }
}

fn quadratic_interpolation(y: &[f32; 3]) -> (f32, f32) {
    let a = 0.5f32 * (y[2] + y[0]) - y[1];
    let b = 0.5f32 * (y[2] - y[0]);
    let c = y[1];
    if a == 0.0 {
        (0.0, y[1])
    } else {
        let ext = -b / (2.0 * a);
        let val = a * ext * ext + b * ext + c;
        (ext, val)
    }
}

fn decimated_search(
    decimation: usize,
    exclude: Interval,
    target_block: &[Vec<f32>],
    target_frames: usize,
    search_seg: &[Vec<f32>],
    search_frames: usize,
    channels: usize,
    energy_target: &[f32],
    energy_cand: &[f32],
) -> usize {
    let num_cand = search_frames - (target_frames - 1);
    let mut dot_prod = vec![0.0f32; channels];
    let mut sim = [0.0f32; 3];

    let mut n = 0usize;
    multi_channel_dot_product(
        target_block,
        0,
        search_seg,
        n,
        channels,
        target_frames,
        &mut dot_prod,
    );
    sim[0] = multi_channel_similarity_measure(
        &dot_prod,
        energy_target,
        &energy_cand[n * channels..],
        channels,
    );

    let mut best_sim = sim[0];
    let mut optimal = 0usize;

    n += decimation;
    if n >= num_cand {
        return 0;
    }

    multi_channel_dot_product(
        target_block,
        0,
        search_seg,
        n,
        channels,
        target_frames,
        &mut dot_prod,
    );
    sim[1] = multi_channel_similarity_measure(
        &dot_prod,
        energy_target,
        &energy_cand[n * channels..],
        channels,
    );

    n += decimation;
    if n >= num_cand {
        return if sim[1] > sim[0] { decimation } else { 0 };
    }

    while n < num_cand {
        multi_channel_dot_product(
            target_block,
            0,
            search_seg,
            n,
            channels,
            target_frames,
            &mut dot_prod,
        );
        sim[2] = multi_channel_similarity_measure(
            &dot_prod,
            energy_target,
            &energy_cand[n * channels..],
            channels,
        );

        if (sim[1] > sim[0] && sim[1] >= sim[2]) || (sim[1] >= sim[0] && sim[1] > sim[2]) {
            let (norm_idx, cand_sim) = quadratic_interpolation(&sim);
            let cand_idx =
                (n as isize) - (decimation as isize) + (norm_idx * decimation as f32 + 0.5) as isize;
            if cand_sim > best_sim && !exclude.contains(cand_idx) && cand_idx >= 0 {
                optimal = cand_idx as usize;
                best_sim = cand_sim;
            }
        } else if n + decimation >= num_cand
            && sim[2] > best_sim
            && !exclude.contains(n as isize)
        {
            optimal = n;
            best_sim = sim[2];
        }
        sim[0] = sim[1];
        sim[1] = sim[2];
        n += decimation;
    }
    optimal
}

fn full_search(
    low_limit: usize,
    high_limit: usize,
    exclude: Interval,
    target_block: &[Vec<f32>],
    target_frames: usize,
    search_block: &[Vec<f32>],
    channels: usize,
    energy_target: &[f32],
    energy_cand: &[f32],
) -> usize {
    let mut dot_prod = vec![0.0f32; channels];
    let mut best_sim = f32::NEG_INFINITY;
    let mut optimal = 0usize;
    for n in low_limit..=high_limit {
        if exclude.contains(n as isize) {
            continue;
        }
        multi_channel_dot_product(
            target_block,
            0,
            search_block,
            n,
            channels,
            target_frames,
            &mut dot_prod,
        );
        let sim = multi_channel_similarity_measure(
            &dot_prod,
            energy_target,
            &energy_cand[n * channels..],
            channels,
        );
        if sim > best_sim {
            best_sim = sim;
            optimal = n;
        }
    }
    optimal
}

fn compute_optimal_index(
    search_block: &[Vec<f32>],
    search_frames: usize,
    target_block: &[Vec<f32>],
    target_frames: usize,
    energy_cand: &mut [f32],
    channels: usize,
    exclude: Interval,
) -> usize {
    let num_cand = search_frames - (target_frames - 1);
    const SEARCH_DECIMATION: usize = 5;
    let mut energy_target = vec![0.0f32; channels];

    multi_channel_moving_block_energies(
        search_block,
        search_frames,
        channels,
        target_frames,
        energy_cand,
    );
    multi_channel_dot_product(
        target_block,
        0,
        target_block,
        0,
        channels,
        target_frames,
        &mut energy_target,
    );

    let opt = decimated_search(
        SEARCH_DECIMATION,
        exclude,
        target_block,
        target_frames,
        search_block,
        search_frames,
        channels,
        &energy_target,
        energy_cand,
    );

    let lim_low = opt.saturating_sub(SEARCH_DECIMATION);
    let lim_high = (num_cand - 1).min(opt + SEARCH_DECIMATION);
    full_search(
        lim_low,
        lim_high,
        exclude,
        target_block,
        target_frames,
        search_block,
        channels,
        &energy_target,
        energy_cand,
    )
}

fn symmetric_hanning_window(len: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; len];
    if len == 0 {
        return out;
    }
    let scale = 2.0f32 * PI / (len as f32);
    for (n, v) in out.iter_mut().enumerate() {
        *v = 0.5f32 * (1.0f32 - (n as f32 * scale).cos());
    }
    out
}

pub struct Scaletempo2Engine {
    opts: Scaletempo2Opts,
    channels: usize,
    samples_per_second: usize,
    muted_partial_frame: f64,
    output_time: f64,
    search_block_center_offset: isize,
    search_block_index: isize,
    num_candidate_blocks: usize,
    target_block_index: isize,
    ola_window_size: usize,
    ola_hop_size: usize,
    num_complete_frames: usize,
    wsola_output_started: bool,
    ola_window: Vec<f32>,
    transition_window: Vec<f32>,
    wsola_output: Vec<Vec<f32>>,
    wsola_output_size: usize,
    optimal_block: Vec<Vec<f32>>,
    search_block: Vec<Vec<f32>>,
    search_block_size: usize,
    target_block: Vec<Vec<f32>>,
    input_buffer: Vec<Vec<f32>>,
    input_buffer_frames: usize,
    input_buffer_final_frames: usize,
    input_buffer_added_silence: usize,
    energy_candidate_blocks: Vec<f32>,
}

impl Scaletempo2Engine {
    pub fn new(opts: Scaletempo2Opts) -> Self {
        Self {
            opts,
            channels: 0,
            samples_per_second: 0,
            muted_partial_frame: 0.0,
            output_time: 0.0,
            search_block_center_offset: 0,
            search_block_index: 0,
            num_candidate_blocks: 0,
            target_block_index: 0,
            ola_window_size: 0,
            ola_hop_size: 0,
            num_complete_frames: 0,
            wsola_output_started: false,
            ola_window: Vec::new(),
            transition_window: Vec::new(),
            wsola_output: Vec::new(),
            wsola_output_size: 0,
            optimal_block: Vec::new(),
            search_block: Vec::new(),
            search_block_size: 0,
            target_block: Vec::new(),
            input_buffer: Vec::new(),
            input_buffer_frames: 0,
            input_buffer_final_frames: 0,
            input_buffer_added_silence: 0,
            energy_candidate_blocks: Vec::new(),
        }
    }

    pub fn set_opts(&mut self, opts: Scaletempo2Opts) {
        self.opts = opts;
    }

    pub fn init(&mut self, channels: usize, rate: usize) {
        self.muted_partial_frame = 0.0;
        self.output_time = 0.0;
        self.search_block_index = 0;
        self.target_block_index = 0;
        self.num_complete_frames = 0;
        self.wsola_output_started = false;
        self.channels = channels;
        self.samples_per_second = rate;

        self.num_candidate_blocks =
            ((self.opts.wsola_search_interval_ms * rate as f32) / 1000.0).max(1.0) as usize;
        let mut ola_w = ((self.opts.ola_window_size_ms * rate as f32) / 1000.0).max(2.0) as usize;
        ola_w += ola_w & 1;
        self.ola_window_size = ola_w;
        self.ola_hop_size = ola_w / 2;
        self.search_block_center_offset =
            (self.num_candidate_blocks / 2) as isize + ((ola_w / 2) as isize - 1);

        self.ola_window = symmetric_hanning_window(ola_w);
        self.transition_window = symmetric_hanning_window(ola_w * 2);

        self.wsola_output_size = ola_w + self.ola_hop_size;
        self.wsola_output = vec![vec![0.0f32; self.wsola_output_size]; channels];
        self.optimal_block = vec![vec![0.0f32; ola_w]; channels];
        self.search_block_size = self.num_candidate_blocks + (ola_w - 1);
        self.search_block = vec![vec![0.0f32; self.search_block_size]; channels];
        self.target_block = vec![vec![0.0f32; ola_w]; channels];

        self.input_buffer_frames = 0;
        self.input_buffer_final_frames = 0;
        self.input_buffer_added_silence = 0;
        let initial = 4 * ola_w.max(self.search_block_size);
        self.input_buffer = vec![vec![0.0f32; initial]; channels];
        self.energy_candidate_blocks = vec![0.0f32; channels * self.num_candidate_blocks];
    }

    pub fn ola_hop_size(&self) -> usize {
        self.ola_hop_size
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn reset(&mut self) {
        self.input_buffer_frames = 0;
        self.input_buffer_final_frames = 0;
        self.input_buffer_added_silence = 0;
        self.output_time = 0.0;
        self.search_block_index = 0;
        self.target_block_index = 0;
        self.num_complete_frames = 0;
        self.wsola_output_started = false;
    }

    pub fn set_final(&mut self) {
        if self.input_buffer_final_frames == 0 {
            self.input_buffer_final_frames = self.input_buffer_frames;
        }
    }

    #[inline]
    fn get_updated_time(&self, playback_rate: f64) -> f64 {
        self.output_time + (self.ola_hop_size as f64) * playback_rate
    }

    #[inline]
    fn get_search_block_index(&self, output_time: f64) -> isize {
        (output_time - self.search_block_center_offset as f64 + 0.5).floor() as isize
    }

    fn frames_needed(&self, playback_rate: f64) -> usize {
        let search_idx = self.get_search_block_index(self.get_updated_time(playback_rate));
        let a = self.target_block_index + self.ola_window_size as isize
            - self.input_buffer_frames as isize;
        let b =
            search_idx + self.search_block_size as isize - self.input_buffer_frames as isize;
        a.max(b).max(0) as usize
    }

    #[inline]
    fn can_perform_wsola(&self, playback_rate: f64) -> bool {
        self.frames_needed(playback_rate) == 0
    }

    pub fn frames_available(&self, playback_rate: f64) -> bool {
        (self.input_buffer_final_frames as isize > self.target_block_index
            && self.input_buffer_final_frames > 0)
            || self.can_perform_wsola(playback_rate)
            || self.num_complete_frames > 0
    }

    pub fn get_latency(&self, playback_rate: f64) -> f64 {
        self.input_buffer_frames as f64
            - self.output_time
            - self.input_buffer_added_silence as f64
            + self.num_complete_frames as f64 * playback_rate
    }

    pub fn fill_input_buffer(&mut self, planes: &[&[f32]], playback_rate: f64) -> usize {
        let frame_size = planes.first().map(|p| p.len()).unwrap_or(0);
        let needed = self.frames_needed(playback_rate);
        let read = needed.min(frame_size);
        if read == 0 {
            return 0;
        }
        let new_len = self.input_buffer_frames + read;
        for i in 0..self.channels {
            if self.input_buffer[i].len() < new_len {
                self.input_buffer[i].resize(new_len, 0.0);
            }
            self.input_buffer[i][self.input_buffer_frames..new_len]
                .copy_from_slice(&planes[i][..read]);
        }
        self.input_buffer_frames = new_len;
        read
    }

    fn add_input_buffer_final_silence(&mut self, playback_rate: f64) {
        let needed = self.frames_needed(playback_rate);
        if needed == 0 {
            return;
        }
        let new_len = self.input_buffer_frames + needed;
        for i in 0..self.channels {
            if self.input_buffer[i].len() < new_len {
                self.input_buffer[i].resize(new_len, 0.0);
            }
            self.input_buffer[i][self.input_buffer_frames..new_len].fill(0.0);
        }
        self.input_buffer_added_silence += needed;
        self.input_buffer_frames = new_len;
    }

    fn seek_input(&mut self, frames: usize) {
        self.input_buffer_frames = self.input_buffer_frames.saturating_sub(frames);
        if self.input_buffer_final_frames > 0 {
            self.input_buffer_final_frames = self.input_buffer_final_frames.saturating_sub(frames);
        }
        for i in 0..self.channels {
            self.input_buffer[i].copy_within(frames..frames + self.input_buffer_frames, 0);
        }
    }

    fn peek_buffer_to_slices(
        &self,
        frames: usize,
        read_offset: usize,
        write_offset: usize,
        dest: &mut [&mut [f32]],
    ) {
        for i in 0..self.channels {
            dest[i][write_offset..write_offset + frames]
                .copy_from_slice(&self.input_buffer[i][read_offset..read_offset + frames]);
        }
    }

    fn peek_audio_with_zero_prepend(
        &self,
        read_offset_frames: isize,
        dest: &mut [Vec<f32>],
        dest_frames: usize,
    ) {
        let mut write_offset = 0usize;
        let mut num_frames = dest_frames;
        let mut read_off = read_offset_frames;
        if read_off < 0 {
            let zeroes = ((-read_off) as usize).min(num_frames);
            read_off = 0;
            num_frames -= zeroes;
            write_offset = zeroes;
            for ch in dest.iter_mut().take(self.channels) {
                ch[..zeroes].fill(0.0);
            }
        }
        let r = read_off as usize;
        for i in 0..self.channels {
            dest[i][write_offset..write_offset + num_frames]
                .copy_from_slice(&self.input_buffer[i][r..r + num_frames]);
        }
    }

    fn target_is_within_search_region(&self) -> bool {
        self.target_block_index >= self.search_block_index
            && self.target_block_index + self.ola_window_size as isize
                <= self.search_block_index + self.search_block_size as isize
    }

    fn get_optimal_block(&mut self) {
        const EXCLUDE_INTERVAL_FRAMES: isize = 160;
        let optimal_index: isize;

        if self.target_is_within_search_region() {
            optimal_index = self.target_block_index;
            let mut opt_buf = std::mem::take(&mut self.optimal_block);
            self.peek_audio_with_zero_prepend(optimal_index, &mut opt_buf, self.ola_window_size);
            self.optimal_block = opt_buf;
        } else {
            let mut tgt_buf = std::mem::take(&mut self.target_block);
            let mut src_buf = std::mem::take(&mut self.search_block);
            self.peek_audio_with_zero_prepend(
                self.target_block_index,
                &mut tgt_buf,
                self.ola_window_size,
            );
            self.peek_audio_with_zero_prepend(
                self.search_block_index,
                &mut src_buf,
                self.search_block_size,
            );

            let last_optimal =
                self.target_block_index - self.ola_hop_size as isize - self.search_block_index;
            let exclude = Interval {
                lo: last_optimal - EXCLUDE_INTERVAL_FRAMES / 2,
                hi: last_optimal + EXCLUDE_INTERVAL_FRAMES / 2,
            };

            let rel_opt = compute_optimal_index(
                &src_buf,
                self.search_block_size,
                &tgt_buf,
                self.ola_window_size,
                &mut self.energy_candidate_blocks,
                self.channels,
                exclude,
            );
            optimal_index = self.search_block_index + rel_opt as isize;

            let mut opt_buf = std::mem::take(&mut self.optimal_block);
            self.peek_audio_with_zero_prepend(optimal_index, &mut opt_buf, self.ola_window_size);

            for k in 0..self.channels {
                let ch_opt = &mut opt_buf[k];
                let ch_tgt = &tgt_buf[k];
                for n in 0..self.ola_window_size {
                    ch_opt[n] = ch_opt[n] * self.transition_window[n]
                        + ch_tgt[n] * self.transition_window[self.ola_window_size + n];
                }
            }

            self.target_block = tgt_buf;
            self.search_block = src_buf;
            self.optimal_block = opt_buf;
        }

        self.target_block_index = optimal_index + self.ola_hop_size as isize;
    }

    fn set_output_time(&mut self, output_time: f64) {
        self.output_time = output_time;
        self.search_block_index = self.get_search_block_index(output_time);
    }

    fn remove_old_input_frames(&mut self) {
        let earliest = self.target_block_index.min(self.search_block_index);
        if earliest <= 0 {
            return;
        }
        let drop = earliest as usize;
        self.seek_input(drop);
        self.target_block_index -= earliest;
        self.output_time -= earliest as f64;
        self.search_block_index -= earliest;
    }

    fn run_one_wsola_iteration(&mut self, playback_rate: f64) -> bool {
        if !self.can_perform_wsola(playback_rate) {
            return false;
        }
        let next_t = self.get_updated_time(playback_rate);
        self.set_output_time(next_t);
        self.remove_old_input_frames();
        self.get_optimal_block();

        let hop = self.ola_hop_size;
        let win = self.ola_window_size;
        for k in 0..self.channels {
            let opt = &self.optimal_block[k];
            let out = &mut self.wsola_output[k][self.num_complete_frames..];
            if self.wsola_output_started {
                for n in 0..hop {
                    out[n] = out[n] * self.ola_window[hop + n] + opt[n] * self.ola_window[n];
                }
                out[hop..hop + hop].copy_from_slice(&opt[hop..win]);
            } else {
                out[..win].copy_from_slice(&opt[..win]);
            }
        }
        self.num_complete_frames += hop;
        self.wsola_output_started = true;
        true
    }

    fn write_completed_frames_to(
        &mut self,
        requested: usize,
        dest_offset: usize,
        dest: &mut [&mut [f32]],
    ) -> usize {
        let rendered = self.num_complete_frames.min(requested);
        if rendered == 0 {
            return 0;
        }
        for i in 0..self.channels {
            dest[i][dest_offset..dest_offset + rendered]
                .copy_from_slice(&self.wsola_output[i][..rendered]);
        }
        let move_n = self.wsola_output_size - rendered;
        for ch in self.wsola_output.iter_mut().take(self.channels) {
            ch.copy_within(rendered..rendered + move_n, 0);
        }
        self.num_complete_frames -= rendered;
        rendered
    }

    fn read_input_buffer(&mut self, dest_size: usize, dest: &mut [&mut [f32]]) -> usize {
        let avail = (self.input_buffer_frames as isize - self.target_block_index).max(0) as usize;
        let frames_to_copy = dest_size.min(avail);
        if frames_to_copy == 0 {
            return 0;
        }
        self.peek_buffer_to_slices(frames_to_copy, self.target_block_index as usize, 0, dest);
        self.seek_input(frames_to_copy);
        frames_to_copy
    }

    pub fn fill_buffer(&mut self, dest: &mut [&mut [f32]], dest_size: usize, playback_rate: f64) -> usize {
        if playback_rate == 0.0 || self.channels == 0 {
            return 0;
        }
        if self.input_buffer_final_frames > 0 {
            self.add_input_buffer_final_silence(playback_rate);
        }

        if playback_rate < self.opts.min_playback_rate as f64
            || (playback_rate > self.opts.max_playback_rate as f64
                && self.opts.max_playback_rate > 0.0)
        {
            let frames_to_render =
                dest_size.min((self.input_buffer_frames as f64 / playback_rate) as usize);
            self.muted_partial_frame += frames_to_render as f64 * playback_rate;
            let seek_frames = self.muted_partial_frame as usize;
            for ch in dest.iter_mut().take(self.channels) {
                ch[..frames_to_render].fill(0.0);
            }
            self.seek_input(seek_frames);
            self.muted_partial_frame -= seek_frames as f64;
            return frames_to_render;
        }

        let slower_step = (self.ola_window_size as f64 * playback_rate).ceil() as usize;
        let faster_step = (self.ola_window_size as f64 / playback_rate).ceil() as usize;
        if self.ola_window_size <= faster_step && slower_step >= self.ola_window_size {
            if self.wsola_output_started {
                self.wsola_output_started = false;
                let t = self.target_block_index as f64;
                self.set_output_time(t);
                self.remove_old_input_frames();
            }
            return self.read_input_buffer(dest_size, dest);
        }

        let mut rendered = 0usize;
        loop {
            rendered += self.write_completed_frames_to(dest_size - rendered, rendered, dest);
            if rendered >= dest_size || !self.run_one_wsola_iteration(playback_rate) {
                break;
            }
        }
        rendered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsola_speedup_and_flush() {
        let mut eng = Scaletempo2Engine::new(Scaletempo2Opts::default());
        eng.init(2, 48000);
        let in_l: Vec<f32> = (0..4800).map(|i| (i as f32 * 0.05).sin()).collect();
        let in_r: Vec<f32> = (0..4800).map(|i| (i as f32 * 0.07).cos()).collect();

        let mut pos = 0usize;
        let mut total_out = 0usize;
        let hop = eng.ola_hop_size();
        let mut out_l = vec![0.0f32; hop];
        let mut out_r = vec![0.0f32; hop];

        while pos < in_l.len() {
            let fed = eng.fill_input_buffer(&[&in_l[pos..], &in_r[pos..]], 2.0);
            pos += fed;
            while eng.frames_available(2.0) {
                let mut dst: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
                let got = eng.fill_buffer(&mut dst, hop, 2.0);
                if got == 0 {
                    break;
                }
                total_out += got;
            }
            if fed == 0 && pos < in_l.len() {
                break;
            }
        }
        eng.set_final();
        while eng.frames_available(2.0) {
            let mut dst: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
            let got = eng.fill_buffer(&mut dst, hop, 2.0);
            if got == 0 {
                break;
            }
            total_out += got;
        }
        // At 2.0x speed, output frame count should be roughly half of 4800 (~2400).
        assert!(total_out > 1800 && total_out < 3000, "got {total_out}");
    }
}
