use thiserror::Error;

#[derive(Debug, Error)]
pub enum EdlError {
    #[error("missing `# mpv EDL v0` header")]
    InvalidHeader,
    #[error("malformed EDL line: {0}")]
    MalformedLine(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdlSegment {
    pub uri: String,
    pub start: Option<f64>,
    pub length: Option<f64>,
}

/// Safe parser for mpv EDL (`# mpv EDL v0`) timeline files including `%len%uri` framing.
pub fn parse_edl(content: &str) -> Result<Vec<EdlSegment>, EdlError> {
    let mut lines = content.lines();
    let first = lines.next().unwrap_or_default().trim();
    if first != "# mpv EDL v0" {
        return Err(EdlError::InvalidHeader);
    }

    let mut segments = Vec::new();
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (uri, rest) = if let Some(after_pct) = line.strip_prefix('%') {
            let Some((len_str, payload)) = after_pct.split_once('%') else {
                return Err(EdlError::MalformedLine(line.to_string()));
            };
            let byte_len: usize = len_str
                .parse()
                .map_err(|_| EdlError::MalformedLine(line.to_string()))?;
            if byte_len > payload.len() || !payload.is_char_boundary(byte_len) {
                return Err(EdlError::MalformedLine(line.to_string()));
            }
            let u = &payload[..byte_len];
            let rem = payload[byte_len..].strip_prefix(',').unwrap_or("");
            (u.to_string(), rem)
        } else if let Some((u, rem)) = line.split_once(',') {
            (u.to_string(), rem)
        } else {
            (line.to_string(), "")
        };

        let mut parts = rest.split(',').filter(|s| !s.is_empty());
        let start = parts.next().and_then(|s| s.parse::<f64>().ok());
        let length = parts.next().and_then(|s| s.parse::<f64>().ok());
        segments.push(EdlSegment { uri, start, length });
    }
    Ok(segments)
}
