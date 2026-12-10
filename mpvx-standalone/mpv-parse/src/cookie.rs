#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cookie {
    pub domain: String,
    pub include_subdomains: bool,
    pub path: String,
    pub secure: bool,
    pub expires: u64,
    pub name: String,
    pub value: String,
}

/// Parse Netscape `cookies.txt` safely without unchecked pointer arithmetic.
pub fn parse_netscape_cookies(content: &str) -> Vec<Cookie> {
    let mut cookies = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || (trimmed.starts_with('#') && !trimmed.starts_with("#HttpOnly_")) {
            continue;
        }
        let clean = trimmed.strip_prefix("#HttpOnly_").unwrap_or(trimmed);
        let parts: Vec<&str> = clean.split('\t').collect();
        if parts.len() < 7 {
            continue;
        }
        let Ok(expires) = parts[4].parse::<u64>() else {
            continue;
        };
        cookies.push(Cookie {
            domain: parts[0].to_ascii_lowercase(),
            include_subdomains: parts[1].eq_ignore_ascii_case("TRUE"),
            path: parts[2].to_string(),
            secure: parts[3].eq_ignore_ascii_case("TRUE"),
            expires,
            name: parts[5].to_string(),
            value: parts[6].to_string(),
        });
    }
    cookies
}
