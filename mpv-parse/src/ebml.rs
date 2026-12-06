pub const EBML_ID_INVALID: u32 = 0xffff_ffff;
pub const EBML_UINT_INVALID: u64 = u64::MAX;
pub const MATROSKA_ID_CLUSTER: u32 = 0x1F43_B675;

#[inline]
pub fn parse_id(data: &[u8]) -> Option<(u32, usize)> {
    let first = *data.first()?;
    if first == 0 {
        return None;
    }
    let len = (first.leading_zeros() as usize) + 1;
    if len > 4 || data.len() < len {
        return None;
    }
    let mut id = first as u32;
    for &b in &data[1..len] {
        id = (id << 8) | (b as u32);
    }
    Some((id, len))
}

#[inline]
pub fn parse_vint_length(data: &[u8]) -> Option<(u64, usize)> {
    let first = *data.first()?;
    if first == 0 {
        return None;
    }
    let leading_zeros = first.leading_zeros() as usize;
    let len = leading_zeros + 1;
    if len > 8 || data.len() < len {
        return None;
    }
    let mask = if len == 8 { 0u8 } else { (1u8 << (8 - len)) - 1 };
    let mut val = (first & mask) as u64;
    let mut all_ones = val == mask as u64;
    for &b in &data[1..len] {
        if b != 0xff {
            all_ones = false;
        }
        val = (val << 8) | (b as u64);
    }
    if all_ones {
        return None;
    }
    Some((val, len))
}

#[inline]
pub fn parse_signed_length(data: &[u8]) -> Option<(i64, usize)> {
    let (u, len) = parse_vint_length(data)?;
    let bias = (1i64 << ((7 * len) - 1)) - 1;
    Some(((u as i64).wrapping_sub(bias), len))
}

#[inline]
pub fn parse_uint(data: &[u8]) -> Option<u64> {
    if data.len() > 8 {
        return None;
    }
    let mut r = 0u64;
    for &b in data {
        r = (r << 8) | (b as u64);
    }
    Some(r)
}

#[inline]
pub fn parse_sint(data: &[u8]) -> Option<i64> {
    if data.len() > 8 {
        return None;
    }
    if data.is_empty() {
        return Some(0);
    }
    let mut r: u64 = if (data[0] & 0x80) != 0 { u64::MAX } else { 0 };
    for &b in data {
        r = (r << 8) | (b as u64);
    }
    Some(r as i64)
}

#[inline]
pub fn find_cluster_id(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == [0x1F, 0x43, 0xB6, 0x75])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ebml_vint_and_cluster_scan() {
        assert_eq!(parse_id(&[0x1F, 0x43, 0xB6, 0x75]), Some((MATROSKA_ID_CLUSTER, 4)));
        assert_eq!(parse_vint_length(&[0x85]), Some((5, 1)));
        assert_eq!(parse_vint_length(&[0xff]), None);
        assert_eq!(parse_sint(&[0xfe]), Some(-2));
        assert_eq!(find_cluster_id(&[0, 1, 0x1F, 0x43, 0xB6, 0x75, 9]), Some(2));
    }
}
