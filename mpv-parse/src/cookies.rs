/// Parses Netscape/Mozilla cookies.txt content into newline-separated
/// Set-Cookie headers expected by FFmpeg lavf and mpv-net.
pub fn parse_cookies_to_lavf(data: &[u8]) -> String {
    let mut out = String::new();
    for raw_line in data.split(|&b| b == b'\n') {
        let mut line = raw_line;
        while line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        // Skip empty lines and Netscape comments (except #HttpOnly_ prefix)
        if line.is_empty() {
            continue;
        }
        if line.starts_with(b"#HttpOnly_") {
            line = &line[b"#HttpOnly_".len()..];
        } else if line[0] == b'#' {
            continue;
        }

        let mut cols = line.splitn(7, |&b| b == b'\t');
        let (Some(domain), Some(_flag), Some(path), Some(secure), Some(_exp), Some(name), Some(val)) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        ) else {
            continue;
        };

        let clean = |s: &[u8]| -> String {
            let trimmed: Vec<u8> = s.iter().copied().filter(|&b| b >= 0x20).collect();
            String::from_utf8_lossy(&trimmed).into_owned()
        };
        let is_secure = secure.first().map(|&b| b == b't' || b == b'T').unwrap_or(false);
        out.push_str(&format!(
            "{}={}; path={}; domain={}; {}\n",
            clean(name),
            clean(val),
            clean(path),
            clean(domain),
            if is_secure { "secure" } else { "" }
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_utf8_and_comments() {
        let txt = b"# Netscape HTTP Cookie File\n.example.com\tTRUE\t/vid\tTRUE\t0\ttok\tval_utf8_\xC3\xA9\n";
        let res = parse_cookies_to_lavf(txt);
        assert!(res.contains("tok=val_utf8_é; path=/vid; domain=.example.com; secure\n"));
    }
}
