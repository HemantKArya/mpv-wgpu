//! Pure scheduling policy. No runtime, allocator or pointers across the ABI.
#![cfg_attr(not(test), no_std)]

#[unsafe(no_mangle)]
pub extern "C" fn mpvx_delay_ms(attempt: u32, entropy: u32, after: i64) -> u32 {
    // Never retry before a server deadline. Decline long waits.
    if after > 10 {
        return 0;
    }
    let base = 125u32 << attempt.min(4);
    (base + entropy % base).max(after.max(0) as u32 * 1000)
}

#[test]
fn deadlines() {
    assert_eq!(mpvx_delay_ms(0, 0, -1), 125);
    assert_eq!(mpvx_delay_ms(1, 10, 2), 2000);
    assert_eq!(mpvx_delay_ms(0, 0, 11), 0);
    assert!(mpvx_delay_ms(u32::MAX, u32::MAX, 0) < 4000);
}

// Grow only on repeated underruns. A stable interval resets the target.
#[unsafe(no_mangle)]
pub extern "C" fn mpvx_rebuffer(base: f64, previous: f64, elapsed: f64) -> f64 {
    if base <= 0.0 || previous < base || elapsed >= 30.0 || elapsed < 0.0 {
        return base;
    }
    let ceiling = if base > 6.0 { base } else { 6.0 };
    let next = previous * 1.5;
    if next > ceiling { ceiling } else { next }
}

#[test]
fn rebuffer() {
    assert_eq!(mpvx_rebuffer(1., 0., 2.), 1.);
    assert_eq!(mpvx_rebuffer(1., 1., 2.), 1.5);
    assert_eq!(mpvx_rebuffer(1., 5., 2.), 6.);
    assert_eq!(mpvx_rebuffer(1., 5., 31.), 1.);
    assert_eq!(mpvx_rebuffer(8., 8., 3.), 8.);
}

// Zero keeps the current edition. Return a conservative bit/s budget only
// after the caller has collected a full sample window.
#[unsafe(no_mangle)]
pub extern "C" fn mpvx_budget(bytes_per_second: u64, buffered: f64,
                               current: i32, speed: f64, stalled: i32) -> i32 {
    if current <= 0 || speed <= 0.0 || buffered < 0.0 {
        return 0;
    }
    let budget = (bytes_per_second as f64 * 8.0 * 0.72 / speed) as i32;
    if stalled != 0 {
        return budget.clamp(1, (current / 2).max(1));
    }
    if buffered < 1.5 && budget > 0 && budget < current {
        return budget;
    }
    if buffered > 6.0 && budget as f64 > current as f64 * 1.4 {
        return budget;
    }
    0
}

#[test]
fn hysteresis() {
    assert_eq!(mpvx_budget(0, 0., 800000, 1., 1), 1);
    assert_eq!(mpvx_budget(500000, 4., 800000, 1., 0), 0);
    assert_eq!(mpvx_budget(500000, 9., 800000, 1., 0), 2880000);
    assert_eq!(mpvx_budget(500000, 9., 800000, 3., 0), 0);
    assert_eq!(mpvx_budget(50000, 1., 800000, 1., 0), 288000);
}
