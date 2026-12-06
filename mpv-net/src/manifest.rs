use url::Url;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Unknown,
    VideoAudioMuxed,
    Video,
    Audio,
    Subtitles,
}

#[derive(Clone, Debug)]
pub struct MediaSegment {
    pub url: String,
    pub duration_secs: f64,
    pub byte_range: Option<(u64, u64)>,
    pub sequence: u64,
    pub discontinuity: bool,
}

#[derive(Clone, Debug)]
pub struct VariantStream {
    pub id: String,
    pub bandwidth_bps: u64,
    pub width: u32,
    pub height: u32,
    pub codecs: String,
    pub frame_rate: f64,
    pub media_url: String,
    pub init_url: Option<String>,
    pub init_byte_range: Option<(u64, u64)>,
    pub segments: Vec<MediaSegment>,
    pub is_live: bool,
    pub target_duration: f64,
    pub media_kind: MediaKind,
}

#[derive(Clone, Debug)]
pub enum ParsedManifest {
    HlsMaster {
        variants: Vec<VariantStream>,
        audio_groups: Vec<VariantStream>,
    },
    HlsMedia {
        segments: Vec<MediaSegment>,
        init_url: Option<String>,
        init_byte_range: Option<(u64, u64)>,
        is_live: bool,
        target_duration: f64,
        has_encryption: bool,
    },
    DashMpd {
        variants: Vec<VariantStream>,
        audio_tracks: Vec<VariantStream>,
        is_live: bool,
        min_buffer_time: f64,
    },
}

pub fn resolve_rel_url(base: &str, rel: &str) -> String {
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return rel.to_string();
    }
    if let Ok(b) = Url::parse(base) {
        if let Ok(joined) = b.join(rel) {
            return joined.to_string();
        }
    }
    rel.to_string()
}

fn parse_attr_list(input: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b',') {
            i += 1;
        }
        let k_start = i;
        while i < bytes.len() && bytes[i] != b'=' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key = input[k_start..i].trim().to_ascii_uppercase();
        i += 1; // skip '='
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' {
            i += 1;
            let v_start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            let v = input[v_start..i].to_string();
            if i < bytes.len() {
                i += 1;
            }
            v
        } else {
            let v_start = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            input[v_start..i].trim().to_string()
        };
        out.push((key, val));
    }
    out
}

fn parse_byterange(spec: &str, default_offset: u64) -> Option<(u64, u64)> {
    let trimmed = spec.trim().trim_matches('"');
    let (len_s, off_s) = match trimmed.split_once('@') {
        Some((l, o)) => (l, Some(o)),
        None => (trimmed, None),
    };
    let len: u64 = len_s.parse().ok()?;
    let off: u64 = match off_s {
        Some(o) => o.parse().ok()?,
        None => default_offset,
    };
    len.checked_add(off).map(|end| (off, end.saturating_sub(1)))
}

pub fn parse_hls(text: &str, base_url: &str) -> Result<ParsedManifest, String> {
    let mut is_master = false;
    let mut variants = Vec::new();
    let mut audio_groups = Vec::new();
    let mut segments = Vec::new();
    let mut init_url: Option<String> = None;
    let mut init_byte_range: Option<(u64, u64)> = None;
    let mut media_seq: u64 = 0;
    let mut target_dur: f64 = 6.0;
    let mut is_live = true;
    let mut has_encryption = false;
    let mut next_dur: f64 = 0.0;
    let mut next_range: Option<(u64, u64)> = None;
    let mut next_offset: u64 = 0;
    let mut next_disc = false;

    let mut pending_stream: Option<(u64, u32, u32, String, f64)> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            is_master = true;
            let attrs = parse_attr_list(rest);
            let mut bw = 0u64;
            let mut w = 0u32;
            let mut h = 0u32;
            let mut codecs = String::new();
            let mut fps = 0.0f64;
            for (k, v) in attrs {
                match k.as_str() {
                    "BANDWIDTH" => {
                        bw = v.parse().unwrap_or(bw);
                    }
                    "AVERAGE-BANDWIDTH" if bw == 0 => {
                        bw = v.parse().unwrap_or(0);
                    }
                    "RESOLUTION" => {
                        if let Some((ws, hs)) = v.split_once('x') {
                            w = ws.parse().unwrap_or(0);
                            h = hs.parse().unwrap_or(0);
                        }
                    }
                    "CODECS" => codecs = v,
                    "FRAME-RATE" => fps = v.parse().unwrap_or(0.0),
                    _ => {}
                }
            }
            pending_stream = Some((bw, w, h, codecs, fps));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            is_master = true;
            let attrs = parse_attr_list(rest);
            let mut typ = String::new();
            let mut uri = String::new();
            let mut id = String::new();
            for (k, v) in attrs {
                match k.as_str() {
                    "TYPE" => typ = v,
                    "URI" => uri = v,
                    "GROUP-ID" | "NAME" if id.is_empty() => id = v,
                    _ => {}
                }
            }
            if typ == "AUDIO" && !uri.is_empty() {
                audio_groups.push(VariantStream {
                    id,
                    bandwidth_bps: 128_000,
                    width: 0,
                    height: 0,
                    codecs: "mp4a.40.2".to_string(),
                    frame_rate: 0.0,
                    media_url: resolve_rel_url(base_url, &uri),
                    init_url: None,
                    init_byte_range: None,
                    segments: Vec::new(),
                    is_live: false,
                    target_duration: 6.0,
                    media_kind: MediaKind::Audio,
                });
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            media_seq = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            target_dur = rest.trim().parse().unwrap_or(6.0);
        } else if line.starts_with("#EXT-X-ENDLIST") {
            is_live = false;
        } else if line.starts_with("#EXT-X-DISCONTINUITY") {
            next_disc = true;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_attr_list(rest);
            if attrs.iter().any(|(k, v)| k == "METHOD" && v != "NONE") {
                has_encryption = true;
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_attr_list(rest);
            for (k, v) in attrs {
                if k == "URI" {
                    init_url = Some(resolve_rel_url(base_url, &v));
                } else if k == "BYTERANGE" {
                    init_byte_range = parse_byterange(&v, 0);
                }
            }
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let dur_str = rest.split(',').next().unwrap_or("0").trim();
            next_dur = dur_str.parse().unwrap_or(0.0);
        } else if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            if let Some(r) = parse_byterange(rest, next_offset) {
                next_offset = r.1 + 1;
                next_range = Some(r);
            }
        } else if !line.starts_with('#') {
            let resolved = resolve_rel_url(base_url, line);
            if let Some((bw, w, h, codecs, fps)) = pending_stream.take() {
                variants.push(VariantStream {
                    id: format!("v_{}", variants.len()),
                    bandwidth_bps: bw,
                    width: w,
                    height: h,
                    codecs,
                    frame_rate: fps,
                    media_url: resolved,
                    init_url: None,
                    init_byte_range: None,
                    segments: Vec::new(),
                    is_live: false,
                    target_duration: target_dur,
                    media_kind: MediaKind::VideoAudioMuxed,
                });
            } else {
                let seq = media_seq + segments.len() as u64;
                segments.push(MediaSegment {
                    url: resolved,
                    duration_secs: next_dur,
                    byte_range: next_range.take(),
                    sequence: seq,
                    discontinuity: next_disc,
                });
                next_disc = false;
            }
        }
    }

    if is_master {
        if variants.is_empty() {
            return Err("HLS master playlist contained zero variants".to_string());
        }
        variants.sort_by_key(|v| v.bandwidth_bps);
        Ok(ParsedManifest::HlsMaster {
            variants,
            audio_groups,
        })
    } else {
        Ok(ParsedManifest::HlsMedia {
            segments,
            init_url,
            init_byte_range,
            is_live,
            target_duration: target_dur,
            has_encryption,
        })
    }
}

fn extract_xml_attr(tag: &str, name: &str) -> Option<String> {
    let needle_dq = format!("{name}=\"");
    if let Some(idx) = tag.find(&needle_dq) {
        let rest = &tag[idx + needle_dq.len()..];
        if let Some(end) = rest.find('"') {
            return Some(rest[..end].to_string());
        }
    }
    let needle_sq = format!("{name}='");
    if let Some(idx) = tag.find(&needle_sq) {
        let rest = &tag[idx + needle_sq.len()..];
        if let Some(end) = rest.find('\'') {
            return Some(rest[..end].to_string());
        }
    }
    None
}

fn expand_dash_template(tmpl: &str, rep_id: &str, bw: u64, num: u64, time: u64) -> String {
    tmpl.replace("$RepresentationID$", rep_id)
        .replace("$Bandwidth$", &bw.to_string())
        .replace("$Number$", &num.to_string())
        .replace("$Time$", &time.to_string())
}

fn parse_iso_duration(s: &str) -> f64 {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix("PT") {
        let mut secs = 0.0f64;
        let mut cur = String::new();
        for ch in rest.chars() {
            if ch.is_ascii_digit() || ch == '.' {
                cur.push(ch);
            } else {
                let v: f64 = cur.parse().unwrap_or(0.0);
                cur.clear();
                match ch {
                    'H' => secs += v * 3600.0,
                    'M' => secs += v * 60.0,
                    'S' => secs += v,
                    _ => {}
                }
            }
        }
        secs
    } else {
        4.0
    }
}

/// Lightweight DASH `.mpd` parser supporting `<Period>`, `<AdaptationSet>`,
/// `<Representation>`, `<BaseURL>`, `<SegmentTemplate>` (`SegmentTimeline` `<S>`
/// and `duration`/`timescale`), and `<SegmentList>`.
pub fn parse_dash(xml: &str, base_url: &str) -> Result<ParsedManifest, String> {
    let is_live = extract_xml_attr(xml, "type")
        .map(|t| t.eq_ignore_ascii_case("dynamic"))
        .unwrap_or(false);
    let min_buffer_time = extract_xml_attr(xml, "minBufferTime")
        .map(|s| parse_iso_duration(&s))
        .unwrap_or(2.0);
    let media_duration = extract_xml_attr(xml, "mediaPresentationDuration")
        .map(|s| parse_iso_duration(&s))
        .unwrap_or(0.0);

    let mut variants = Vec::new();
    let mut audio_tracks = Vec::new();

    // Parse AdaptationSet blocks
    let mut pos = 0;
    while let Some(as_rel) = xml[pos..].find("<AdaptationSet") {
        let as_start = pos + as_rel;
        let as_end = xml[as_start..]
            .find("</AdaptationSet>")
            .map(|e| as_start + e)
            .unwrap_or(xml.len());
        let as_block = &xml[as_start..as_end];
        let as_header_end = as_block.find('>').unwrap_or(as_block.len());
        let as_header = &as_block[..as_header_end];

        let mime = extract_xml_attr(as_header, "mimeType").unwrap_or_default();
        let content_type = extract_xml_attr(as_header, "contentType").unwrap_or_default();
        let is_audio = mime.starts_with("audio") || content_type == "audio";
        let is_video = mime.starts_with("video") || content_type == "video" || !is_audio;

        let as_tmpl = as_block
            .find("<SegmentTemplate")
            .map(|i| &as_block[i..as_block[i..].find('>').map(|e| i + e).unwrap_or(as_block.len())]);

        let mut rep_pos = 0;
        while let Some(r_rel) = as_block[rep_pos..].find("<Representation") {
            let r_start = rep_pos + r_rel;
            let r_end = as_block[r_start..]
                .find("</Representation>")
                .map(|e| r_start + e)
                .unwrap_or_else(|| {
                    as_block[r_start..]
                        .find("/>")
                        .map(|e| r_start + e + 2)
                        .unwrap_or(as_block.len())
                });
            let rep_block = &as_block[r_start..r_end];
            let rep_hdr = &rep_block[..rep_block.find('>').unwrap_or(rep_block.len())];

            let id = extract_xml_attr(rep_hdr, "id")
                .unwrap_or_else(|| format!("rep_{}", variants.len() + audio_tracks.len()));
            let bw: u64 = extract_xml_attr(rep_hdr, "bandwidth")
                .and_then(|s| s.parse().ok())
                .unwrap_or(500_000);
            let width: u32 = extract_xml_attr(rep_hdr, "width")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let height: u32 = extract_xml_attr(rep_hdr, "height")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let codecs = extract_xml_attr(rep_hdr, "codecs").unwrap_or_default();

            let rep_base = if let Some(b_idx) = rep_block.find("<BaseURL>") {
                if let Some(b_end) = rep_block[b_idx + 9..].find("</BaseURL>") {
                    Some(resolve_rel_url(
                        base_url,
                        rep_block[b_idx + 9..b_idx + 9 + b_end].trim(),
                    ))
                } else {
                    None
                }
            } else {
                None
            };

            let tmpl_hdr = rep_block
                .find("<SegmentTemplate")
                .map(|i| &rep_block[i..rep_block[i..].find('>').map(|e| i + e).unwrap_or(rep_block.len())])
                .or(as_tmpl);

            let mut init_url = None;
            let mut segs = Vec::new();
            let mut target_dur = 4.0f64;

            if let Some(th) = tmpl_hdr {
                if let Some(init_t) = extract_xml_attr(th, "initialization") {
                    let expanded = expand_dash_template(&init_t, &id, bw, 0, 0);
                    init_url = Some(resolve_rel_url(base_url, &expanded));
                }
                let media_t = extract_xml_attr(th, "media").unwrap_or_default();
                let timescale: f64 = extract_xml_attr(th, "timescale")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1.0);
                let start_num: u64 = extract_xml_attr(th, "startNumber")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1);

                if !media_t.is_empty() {
                    if let Some(tl_start) = as_block.find("<SegmentTimeline>") {
                        let tl_end = as_block[tl_start..]
                            .find("</SegmentTimeline>")
                            .map(|e| tl_start + e)
                            .unwrap_or(as_block.len());
                        let tl = &as_block[tl_start..tl_end];
                        let mut cur_t = 0u64;
                        let mut seq = start_num;
                        let mut sp = 0;
                        while let Some(sr) = tl[sp..].find("<S ") {
                            let s_abs = sp + sr;
                            let s_end = tl[s_abs..].find('>').map(|e| s_abs + e).unwrap_or(tl.len());
                            let s_tag = &tl[s_abs..s_end];
                            if let Some(t) = extract_xml_attr(s_tag, "t").and_then(|v| v.parse().ok()) {
                                cur_t = t;
                            }
                            let d: u64 = extract_xml_attr(s_tag, "d")
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(1);
                            let r: i64 = extract_xml_attr(s_tag, "r")
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(0);
                            let reps = if r >= 0 { (r as u64) + 1 } else { 1 };
                            for _ in 0..reps {
                                let dur = (d as f64) / timescale.max(1.0);
                                target_dur = dur;
                                let m = expand_dash_template(&media_t, &id, bw, seq, cur_t);
                                segs.push(MediaSegment {
                                    url: resolve_rel_url(base_url, &m),
                                    duration_secs: dur,
                                    byte_range: None,
                                    sequence: seq,
                                    discontinuity: false,
                                });
                                cur_t = cur_t.saturating_add(d);
                                seq += 1;
                            }
                            sp = s_end;
                        }
                    } else if let Some(d) = extract_xml_attr(th, "duration").and_then(|v| v.parse::<u64>().ok()) {
                        let dur = (d as f64) / timescale.max(1.0);
                        target_dur = dur.max(0.1);
                        let count = if media_duration > 0.0 {
                            (media_duration / target_dur).ceil().clamp(1.0, 2000.0) as u64
                        } else {
                            1
                        };
                        for k in 0..count {
                            let seq = start_num + k;
                            let m = expand_dash_template(&media_t, &id, bw, seq, k * d);
                            segs.push(MediaSegment {
                                url: resolve_rel_url(base_url, &m),
                                duration_secs: target_dur,
                                byte_range: None,
                                sequence: seq,
                                discontinuity: false,
                            });
                        }
                    }
                }
            } else if let Some(burl) = rep_base.clone() {
                segs.push(MediaSegment {
                    url: burl,
                    duration_secs: media_duration.max(1.0),
                    byte_range: None,
                    sequence: 0,
                    discontinuity: false,
                });
            }

            let media_url = rep_base.unwrap_or_else(|| base_url.to_string());
            let vs = VariantStream {
                id,
                bandwidth_bps: bw,
                width,
                height,
                codecs,
                frame_rate: 0.0,
                media_url,
                init_url,
                init_byte_range: None,
                segments: segs,
                is_live,
                target_duration: target_dur,
                media_kind: if is_audio {
                    MediaKind::Audio
                } else {
                    MediaKind::Video
                },
            };
            if is_audio {
                audio_tracks.push(vs);
            } else if is_video {
                variants.push(vs);
            }

            rep_pos = r_end.max(r_start + 1);
        }
        pos = as_end.max(as_start + 1);
    }

    variants.sort_by_key(|v| v.bandwidth_bps);
    audio_tracks.sort_by_key(|v| v.bandwidth_bps);
    if variants.is_empty() && audio_tracks.is_empty() {
        return Err("DASH MPD contained no playable representations".to_string());
    }

    Ok(ParsedManifest::DashMpd {
        variants,
        audio_tracks,
        is_live,
        min_buffer_time,
    })
}
