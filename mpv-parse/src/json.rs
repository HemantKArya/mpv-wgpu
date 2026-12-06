#[derive(Debug, Clone, PartialEq)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Vec<u8>),
    Array(Vec<JsonVal>),
    Object(Vec<(Vec<u8>, JsonVal)>),
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: i32) -> Result<JsonVal, ()> {
        if depth <= 0 {
            return Err(());
        }
        self.skip_ws();
        let b = self.peek().ok_or(())?;
        match b {
            b'{' => self.parse_object(depth - 1),
            b'[' => self.parse_array(depth - 1),
            b'"' => Ok(JsonVal::Str(self.parse_string()?)),
            b't' => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Ok(JsonVal::Bool(true))
                } else {
                    Err(())
                }
            }
            b'f' => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Ok(JsonVal::Bool(false))
                } else {
                    Err(())
                }
            }
            b'n' => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(JsonVal::Null)
                } else {
                    Err(())
                }
            }
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(()),
        }
    }

    fn parse_id(&mut self) -> Result<Vec<u8>, ()> {
        let start = self.pos;
        let first = self.peek().ok_or(())?;
        if !(first.is_ascii_alphabetic() || first == b'_') {
            return Err(());
        }
        self.pos += 1;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(self.bytes[start..self.pos].to_vec())
    }

    fn parse_hex_n(&mut self, n: usize) -> Result<u32, ()> {
        if self.pos + n > self.bytes.len() {
            return Err(());
        }
        let mut val = 0u32;
        for &b in &self.bytes[self.pos..self.pos + n] {
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u32,
                b'a'..=b'f' => (b - b'a' + 10) as u32,
                b'A'..=b'F' => (b - b'A' + 10) as u32,
                _ => return Err(()),
            };
            val = (val << 4) | d;
        }
        self.pos += n;
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<Vec<u8>, ()> {
        if !self.eat(b'"') {
            return Err(());
        }
        let mut out = Vec::new();
        while let Some(b) = self.peek() {
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self.peek().ok_or(())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push(b'"'),
                    b'\\' => out.push(b'\\'),
                    b'/' => out.push(b'/'),
                    b'b' => out.push(b'\x08'),
                    b'f' => out.push(b'\x0c'),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'x' => {
                        let byte = self.parse_hex_n(2)? as u8;
                        out.push(byte);
                    }
                    b'u' => {
                        let code = self.parse_hex_n(4)?;
                        let ch = if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes[self.pos..].starts_with(b"\\u") {
                                self.pos += 2;
                                let low = self.parse_hex_n(4)?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(());
                                }
                                let cp = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                                char::from_u32(cp).ok_or(())?
                            } else {
                                return Err(());
                            }
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err(());
                        } else {
                            char::from_u32(code).ok_or(())?
                        };
                        let mut tmp = [0u8; 4];
                        let s = ch.encode_utf8(&mut tmp);
                        out.extend_from_slice(s.as_bytes());
                    }
                    _ => return Err(()),
                }
            } else {
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c == b'"' || c == b'\\' {
                        break;
                    }
                    self.pos += 1;
                }
                out.extend_from_slice(&self.bytes[start..self.pos]);
            }
        }
        Err(())
    }

    fn parse_number(&mut self) -> Result<JsonVal, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digit_start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == digit_start {
            return Err(());
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            let save = self.pos;
            self.pos += 1;
            let frac_start = self.pos;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos > frac_start {
                is_float = true;
            } else {
                self.pos = save;
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            let save = self.pos;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos > exp_start {
                is_float = true;
            } else {
                self.pos = save;
            }
        }

        let token = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        if !is_float {
            if let Ok(iv) = token.parse::<i64>() {
                return Ok(JsonVal::Int(iv));
            }
        }
        let fv = token.parse::<f64>().map_err(|_| ())?;
        if fv.is_finite() {
            Ok(JsonVal::Float(fv))
        } else {
            Err(())
        }
    }

    fn parse_array(&mut self, depth: i32) -> Result<JsonVal, ()> {
        if !self.eat(b'[') {
            return Err(());
        }
        let mut items = Vec::new();
        let mut need_comma = false;
        loop {
            self.skip_ws();
            if self.eat(b']') {
                return Ok(JsonVal::Array(items));
            }
            if need_comma {
                return Err(());
            }
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            need_comma = !self.eat(b',');
        }
    }

    fn parse_object(&mut self, depth: i32) -> Result<JsonVal, ()> {
        if !self.eat(b'{') {
            return Err(());
        }
        let mut entries = Vec::new();
        let mut need_comma = false;
        loop {
            self.skip_ws();
            if self.eat(b'}') {
                return Ok(JsonVal::Object(entries));
            }
            if need_comma {
                return Err(());
            }
            let key = if self.peek() == Some(b'"') {
                self.parse_string()?
            } else {
                self.parse_id()?
            };
            self.skip_ws();
            if !(self.eat(b':') || self.eat(b'=')) {
                return Err(());
            }
            let val = self.parse_value(depth)?;
            entries.push((key, val));
            self.skip_ws();
            need_comma = !self.eat(b',');
        }
    }
}

/// Parses JSON (including UTF-16 surrogate pairs and mpv's lenient extensions)
/// without mutating input. Returns `(parsed_value, consumed_byte_len)`.
pub fn parse_json_lenient(input: &[u8], max_depth: i32) -> Result<(JsonVal, usize), ()> {
    let mut p = Parser::new(input);
    let val = p.parse_value(max_depth)?;
    Ok((val, p.pos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_vectors_and_surrogates() {
        let inp = br#"{"a":123, b="\uD83D\uDE00",}"#;
        let (v, len) = parse_json_lenient(inp, 50).unwrap();
        assert_eq!(len, inp.len());
        assert_eq!(
            v,
            JsonVal::Object(vec![
                (b"a".to_vec(), JsonVal::Int(123)),
                (b"b".to_vec(), JsonVal::Str("😀".as_bytes().to_vec())),
            ])
        );
        assert!(parse_json_lenient(b"[1,,2]", 50).is_err());
        assert!(parse_json_lenient(b"[,]", 50).is_err());
        assert!(parse_json_lenient(br#"{"a":b}"#, 50).is_err());
        assert!(parse_json_lenient(br#"{1a:"b"}"#, 50).is_err());
        assert!(parse_json_lenient(b"[[[[1]]]]", 2).is_err());
    }
}
