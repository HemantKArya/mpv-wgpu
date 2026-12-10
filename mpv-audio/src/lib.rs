pub mod ring;
pub mod scaletempo2;

pub use ring::SpscAudioRing;
pub use scaletempo2::WsolaProcessor;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spsc_ring_wraparound() {
        let ring = SpscAudioRing::new(64);
        let input: Vec<f32> = (0..48).map(|i| i as f32).collect();
        assert_eq!(ring.write(&input), 48);
        let mut out = vec![0.0f32; 32];
        assert_eq!(ring.read(&mut out), 32);
        assert_eq!(out[0], 0.0);
        assert_eq!(out[31], 31.0);
        // Write across wrap boundary
        assert_eq!(ring.write(&input), 48);
        assert_eq!(ring.available_read(), 64);
    }

    #[test]
    fn wsola_time_stretch_produces_finite_audio() {
        let mut wsola = WsolaProcessor::new(48_000, 2, 1.5);
        let mut input = vec![0.0f32; 48_000 * 2];
        for i in 0..48_000 {
            let s = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
            input[i * 2] = s;
            input[i * 2 + 1] = s;
        }
        let mut out = vec![0.0f32; 48_000 * 2];
        let frames = wsola.process(&input, &mut out);
        assert!(frames > 20_000 && frames < 40_000);
        assert!(out[..frames * 2].iter().all(|v| v.is_finite()));
    }
}
