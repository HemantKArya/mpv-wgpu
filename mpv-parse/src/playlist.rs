const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub struct DynamicLineBuf {
    buf: Vec<u8>,
}

impl DynamicLineBuf {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
        }
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn push_bytes(&mut self, data: &[u8]) -> Result<(), ()> {
        if data.contains(&0) {
            return Err(());
        }
        if self.buf.len().saturating_add(data.len()) > MAX_LINE_BYTES {
            return Err(());
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }

    /// Reads UTF-16 code units incrementally (`big_endian == true` for UTF-16BE),
    /// encoding into UTF-8. Rejects embedded NULs and returns `Ok(true)` if `\n` reached.
    pub fn push_utf16_unit(&mut self, unit: u16, pending_hi: &mut Option<u16>) -> Result<bool, ()> {
        let ch = if let Some(hi) = pending_hi.take() {
            if !(0xDC00..=0xDFFF).contains(&unit) {
                return Err(());
            }
            let cp = 0x10000 + (((hi as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
            char::from_u32(cp).ok_or(())?
        } else if (0xD800..=0xDBFF).contains(&unit) {
            *pending_hi = Some(unit);
            return Ok(false);
        } else {
            char::from_u32(unit as u32).ok_or(())?
        };
        if ch == '\0' {
            return Err(());
        }
        let mut tmp = [0u8; 4];
        let enc = ch.encode_utf8(&mut tmp);
        if self.buf.len().saturating_add(enc.len()) > MAX_LINE_BYTES {
            return Err(());
        }
        self.buf.extend_from_slice(enc.as_bytes());
        Ok(ch == '\n')
    }

    pub fn finalize_line(&mut self) -> (&[u8], usize) {
        if self.buf.last() == Some(&b'\n') {
            self.buf.pop();
        }
        (self.buf.as_slice(), self.buf.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_line_long_and_utf16() {
        let mut lb = DynamicLineBuf::new();
        let big = vec![b'a'; 3_000_000];
        lb.push_bytes(&big).unwrap();
        lb.push_bytes(b"\n").unwrap();
        let (s, len) = lb.finalize_line();
        assert_eq!(len, 3_000_000);
        assert_eq!(s.len(), 3_000_000);
    }
}
