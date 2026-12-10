#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistEntry {
    pub uri: String,
    pub title: Option<String>,
    pub duration_secs: Option<i64>,
}

/// Safe M3U / M3U8 playlist parser.
pub fn parse_m3u(content: &str) -> Vec<PlaylistEntry> {
    let mut entries = Vec::new();
    let mut pending_title: Option<String> = None;
    let mut pending_duration: Option<i64> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(inf) = line.strip_prefix("#EXTINF:") {
            if let Some((dur, title)) = inf.split_once(',') {
                pending_duration = dur.trim().parse::<f64>().ok().map(|d| d as i64);
                let t = title.trim();
                pending_title = if t.is_empty() { None } else { Some(t.to_string()) };
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        entries.push(PlaylistEntry {
            uri: line.to_string(),
            title: pending_title.take(),
            duration_secs: pending_duration.take(),
        });
    }
    entries
}

/// Safe PLS playlist parser.
pub fn parse_pls(content: &str) -> Vec<PlaylistEntry> {
    let mut files = std::collections::BTreeMap::<u32, String>::new();
    let mut titles = std::collections::BTreeMap::<u32, String>::new();
    let mut lengths = std::collections::BTreeMap::<u32, i64>::new();

    for line in content.lines().map(str::trim) {
        let Some((k, v)) = line.split_once('=') else { continue };
        let kl = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if let Some(num) = kl.strip_prefix("file").and_then(|s| s.parse::<u32>().ok()) {
            files.insert(num, val.to_string());
        } else if let Some(num) = kl.strip_prefix("title").and_then(|s| s.parse::<u32>().ok()) {
            titles.insert(num, val.to_string());
        } else if let Some(num) = kl.strip_prefix("length").and_then(|s| s.parse::<u32>().ok()) {
            if let Ok(d) = val.parse::<i64>() {
                lengths.insert(num, d);
            }
        }
    }

    files
        .into_iter()
        .map(|(idx, uri)| PlaylistEntry {
            uri,
            title: titles.remove(&idx),
            duration_secs: lengths.remove(&idx),
        })
        .collect()
}
