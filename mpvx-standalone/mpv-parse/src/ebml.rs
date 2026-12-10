use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum EbmlError {
    #[error("unexpected EOF while decoding EBML VINT")]
    UnexpectedEof,
    #[error("invalid EBML VINT leading zero byte")]
    InvalidVint,
}

/// Zero-copy Matroska/WebM EBML Variable-Size Integer (VINT) decoder.
/// Returns `(decoded_value, bytes_consumed)`.
pub fn read_vint(buf: &[u8]) -> Result<(u64, usize), EbmlError> {
    let first = *buf.first().ok_or(EbmlError::UnexpectedEof)?;
    if first == 0 {
        return Err(EbmlError::InvalidVint);
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(EbmlError::InvalidVint);
    }
    if buf.len() < len {
        return Err(EbmlError::UnexpectedEof);
    }
    let mask = if len == 8 { 0 } else { (1u8 << (8 - len)) - 1 };
    let mut val = (first & mask) as u64;
    for &b in &buf[1..len] {
        val = (val << 8) | (b as u64);
    }
    Ok((val, len))
}
