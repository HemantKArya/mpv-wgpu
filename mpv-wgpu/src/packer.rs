#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PackPos {
    pub x: i32,
    pub y: i32,
}

#[derive(Copy, Clone)]
struct SkylineNode {
    x: i32,
    y: i32,
    width: i32,
}

fn try_skyline_pack(
    rects: &[PackPos],
    order: &[usize],
    w: i32,
    h: i32,
    out_pos: &mut [PackPos],
) -> Option<(i32, i32)> {
    let mut skyline = Vec::with_capacity(64);
    skyline.push(SkylineNode { x: 0, y: 0, width: w });
    let mut used_w = 0i32;
    let mut used_h = 0i32;

    for &idx in order {
        let rw = rects[idx].x;
        let rh = rects[idx].y;
        if rw == 0 || rh == 0 {
            out_pos[idx] = PackPos { x: 0, y: 0 };
            continue;
        }
        if rw > w || rh > h {
            return None;
        }

        let mut best_y = i32::MAX;
        let mut best_x = 0i32;
        let mut best_w = i32::MAX;
        let mut best_i = usize::MAX;

        for i in 0..skyline.len() {
            let x = skyline[i].x;
            if x + rw > w {
                break;
            }
            let mut width_left = rw;
            let mut max_y = skyline[i].y;
            let mut j = i;
            let mut fits = true;
            while width_left > 0 {
                if j >= skyline.len() {
                    fits = false;
                    break;
                }
                max_y = max_y.max(skyline[j].y);
                if max_y + rh > h {
                    fits = false;
                    break;
                }
                width_left -= skyline[j].width;
                j += 1;
            }
            if fits && (max_y < best_y || (max_y == best_y && skyline[i].width < best_w)) {
                best_y = max_y;
                best_x = x;
                best_w = skyline[i].width;
                best_i = i;
            }
        }

        if best_i == usize::MAX {
            return None;
        }

        out_pos[idx] = PackPos { x: best_x, y: best_y };
        used_w = used_w.max(best_x + rw);
        used_h = used_h.max(best_y + rh);

        // Insert new node at `best_i`
        let new_node = SkylineNode {
            x: best_x,
            y: best_y + rh,
            width: rw,
        };
        skyline.insert(best_i, new_node);

        // Shrink/remove covered nodes to the right
        let right_edge = best_x + rw;
        let mut k = best_i + 1;
        while k < skyline.len() {
            let prev_end = skyline[k - 1].x + skyline[k - 1].width;
            if skyline[k].x < right_edge {
                let shrink = right_edge - skyline[k].x;
                if skyline[k].width <= shrink {
                    skyline.remove(k);
                    continue;
                } else {
                    skyline[k].x += shrink;
                    skyline[k].width -= shrink;
                    break;
                }
            } else if prev_end <= skyline[k].x {
                break;
            }
            k += 1;
        }

        // Merge adjacent skyline segments of identical height
        let mut m = 0usize;
        while m + 1 < skyline.len() {
            if skyline[m].y == skyline[m + 1].y {
                skyline[m].width += skyline[m + 1].width;
                skyline.remove(m + 1);
            } else {
                m += 1;
            }
        }
    }

    Some((used_w.min(w), used_h.min(h)))
}

#[inline]
fn next_pow2(v: i32) -> i32 {
    if v <= 1 {
        1
    } else {
        1i32.checked_shl(32 - (v - 1).leading_zeros()).unwrap_or(i32::MAX)
    }
}

/// Safe skyline 2D atlas packer preserving mpv's `bitmap_packer` contract:
/// - `in_sizes` may be mutated to include `padding * 2` on non-empty rects (matching C behavior)
/// - `w` and `h` remain powers of 2
/// - returns `-1` if packing exceeds `(w_max, h_max)`, `1` if `w`/`h` increased, `0` otherwise.
pub fn pack_rects(
    in_sizes: &mut [PackPos],
    out_pos: &mut [PackPos],
    w: &mut i32,
    h: &mut i32,
    w_max: i32,
    h_max: i32,
    padding: i32,
    used_w: &mut i32,
    used_h: &mut i32,
) -> i32 {
    let count = in_sizes.len().min(out_pos.len());
    if count == 0 {
        return 0;
    }

    let w_orig = *w;
    let h_orig = *h;
    let mut xmax = 0i32;
    let mut ymax = 0i32;

    for r in in_sizes.iter_mut().take(count) {
        if r.x <= 0 || r.y <= 0 {
            *r = PackPos { x: 0, y: 0 };
        } else {
            r.x = r.x.saturating_add(padding.saturating_mul(2));
            r.y = r.y.saturating_add(padding.saturating_mul(2));
        }
        if r.x < 0 || r.x > 65535 || r.y < 0 || r.y > 65535 {
            return -1;
        }
        xmax = xmax.max(r.x);
        ymax = ymax.max(r.y);
    }

    let w_lim = if w_max > 0 { w_max } else { i32::MAX };
    let h_lim = if h_max > 0 { h_max } else { i32::MAX };

    if xmax > *w {
        *w = next_pow2(xmax).min(w_lim);
    }
    if ymax > *h {
        *h = next_pow2(ymax).min(h_lim);
    }
    if *w < xmax || *h < ymax {
        *w = w_orig;
        *h = h_orig;
        return -1;
    }

    // Sort descending by height then width for tightest skyline fill
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|&a, &b| {
        in_sizes[b]
            .y
            .cmp(&in_sizes[a].y)
            .then_with(|| in_sizes[b].x.cmp(&in_sizes[a].x))
    });

    loop {
        if let Some((uw, uh)) = try_skyline_pack(&in_sizes[..count], &order, *w, *h, &mut out_pos[..count]) {
            *used_w = uw;
            *used_h = uh;
            if padding != 0 {
                for p in out_pos.iter_mut().take(count) {
                    p.x += padding;
                    p.y += padding;
                }
            }
            return i32::from(*w != w_orig || *h != h_orig);
        }

        if *w <= *h && *w < w_lim {
            *w = (*w).saturating_mul(2).min(w_lim);
        } else if *h < h_lim {
            *h = (*h).saturating_mul(2).min(h_lim);
        } else {
            *w = w_orig;
            *h = h_orig;
            return -1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skyline_packs_without_overlap_and_pow2() {
        let mut sizes = vec![
            PackPos { x: 40, y: 30 },
            PackPos { x: 100, y: 20 },
            PackPos { x: 25, y: 50 },
            PackPos { x: 64, y: 64 },
            PackPos { x: 0, y: 10 },
        ];
        let mut out = vec![PackPos::default(); sizes.len()];
        let (mut w, mut h, mut uw, mut uh) = (0, 0, 0, 0);
        let rc = pack_rects(&mut sizes, &mut out, &mut w, &mut h, 512, 512, 1, &mut uw, &mut uh);
        assert_eq!(rc, 1);
        assert!((w as u32).is_power_of_two() && (h as u32).is_power_of_two());
        assert!(uw <= w && uh <= h);
        // Verify placed padded rects do not overlap
        for i in 0..sizes.len() {
            if sizes[i].x == 0 {
                continue;
            }
            let ax0 = out[i].x - 1;
            let ay0 = out[i].y - 1;
            let ax1 = ax0 + sizes[i].x;
            let ay1 = ay0 + sizes[i].y;
            for j in (i + 1)..sizes.len() {
                if sizes[j].x == 0 {
                    continue;
                }
                let bx0 = out[j].x - 1;
                let by0 = out[j].y - 1;
                let bx1 = bx0 + sizes[j].x;
                let by1 = by0 + sizes[j].y;
                assert!(ax1 <= bx0 || bx1 <= ax0 || ay1 <= by0 || by1 <= ay0);
            }
        }
    }
}
