use std::process::Stdio;
use std::time::Duration;

use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE};
use serde::Deserialize;
use tokio::process::Command;

use crate::client::{build_http_client, is_proxy_disabled, shared_runtime, NetClientConfig};
use crate::http_stream::{is_response_compressed, parse_content_range, reconcile_content_length};
use crate::manifest::{parse_dash, parse_hls, ParsedManifest};

#[derive(Clone, Debug)]
pub enum ResolvedMedia {
    DirectHttp {
        final_url: String,
        content_type: Option<String>,
        supports_range: bool,
        content_length: Option<u64>,
    },
    Manifest {
        final_url: String,
        manifest: ParsedManifest,
    },
    Extracted {
        title: Option<String>,
        video_url: String,
        audio_url: Option<String>,
    },
}

/// Fast native HTTP/2 URL resolver: follows redirects with pooled TLS + checks
/// HLS/DASH manifests in <150 ms without spawning any external Python process.
pub fn resolve_url(url: &str, cfg: &NetClientConfig) -> Result<ResolvedMedia, String> {
    let client = build_http_client(cfg)?;
    shared_runtime().block_on(async {
        let resp = client
            .get(url)
            .header(ACCEPT_ENCODING, "identity")
            .header(RANGE, "bytes=0-16383")
            .send()
            .await
            .map_err(|e| format!("Failed resolving {url}: {e}"))?;

        let status = resp.status();
        if status == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED {
            return Err(format!(
                "HTTP 407 Proxy Authentication Required resolving {url}"
            ));
        }
        if !status.is_success() {
            return Err(format!("HTTP {status} resolving {url}"));
        }
        let final_url = resp.url().to_string();
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let supports_range = status == reqwest::StatusCode::PARTIAL_CONTENT
            || resp
                .headers()
                .get(reqwest::header::ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.eq_ignore_ascii_case("bytes"))
                .unwrap_or(false);
        let parsed_cr = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);
        let raw_cl = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let content_length = if is_response_compressed(resp.headers()) {
            None
        } else if status == reqwest::StatusCode::PARTIAL_CONTENT {
            parsed_cr.and_then(|c| c.total)
        } else {
            reconcile_content_length(raw_cl, parsed_cr.as_ref())
        };

        let looks_hls = final_url.contains(".m3u8")
            || ctype
                .as_deref()
                .map(|c| c.contains("mpegurl"))
                .unwrap_or(false);
        let looks_dash = final_url.contains(".mpd")
            || ctype
                .as_deref()
                .map(|c| c.contains("dash+xml"))
                .unwrap_or(false);

        if looks_hls || looks_dash {
            // Ensure full manifest body if ranged response clipped
            let full_text = if status == reqwest::StatusCode::PARTIAL_CONTENT {
                let full_resp = client
                    .get(&final_url)
                    .send()
                    .await
                    .map_err(|e| format!("Failed fetching full manifest {final_url}: {e}"))?;
                full_resp
                    .text()
                    .await
                    .map_err(|e| format!("Manifest UTF-8 read error: {e}"))?
            } else {
                resp.text()
                    .await
                    .map_err(|e| format!("Manifest UTF-8 read error: {e}"))?
            };

            let manifest = if looks_hls || full_text.trim_start().starts_with("#EXTM3U") {
                parse_hls(&full_text, &final_url)?
            } else {
                parse_dash(&full_text, &final_url)?
            };
            return Ok(ResolvedMedia::Manifest {
                final_url,
                manifest,
            });
        }

        Ok(ResolvedMedia::DirectHttp {
            final_url,
            content_type: ctype,
            supports_range,
            content_length,
        })
    })
}

#[derive(Deserialize)]
struct YtdlJson {
    title: Option<String>,
    url: Option<String>,
    requested_formats: Option<Vec<YtdlFormat>>,
}

#[derive(Deserialize)]
struct YtdlFormat {
    url: Option<String>,
    vcodec: Option<String>,
    acodec: Option<String>,
}

/// Optional fallback extractor wrapping `yt-dlp --dump-single-json` with strict
/// timeout and `kill_on_drop(true)` process cleanup.
pub fn resolve_with_ytdl(binary: &str, url: &str, timeout_secs: f64) -> Result<ResolvedMedia, String> {
    resolve_with_ytdl_with_proxy(binary, url, timeout_secs, None)
}

/// Same as [`resolve_with_ytdl`], forwarding an explicit HTTP/SOCKS proxy to `yt-dlp`.
pub fn resolve_with_ytdl_with_proxy(
    binary: &str,
    url: &str,
    timeout_secs: f64,
    proxy: Option<&str>,
) -> Result<ResolvedMedia, String> {
    let bin = if binary.is_empty() { "yt-dlp" } else { binary };
    shared_runtime().block_on(async {
        let mut cmd = Command::new(bin);
        cmd.arg("--no-playlist")
            .arg("--dump-single-json")
            .arg("--no-warnings")
            .arg("--skip-download");
        if let Some(p) = proxy.map(str::trim).filter(|p| !p.is_empty()) {
            if is_proxy_disabled(p) {
                cmd.arg("--proxy").arg("");
            } else {
                cmd.arg("--proxy").arg(p);
            }
        }
        cmd.arg(url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let dur = Duration::from_secs_f64(timeout_secs.max(2.0));
        let out = tokio::time::timeout(dur, cmd.output())
            .await
            .map_err(|_| format!("{bin} timed out after {dur:?}"))?
            .map_err(|e| format!("Failed spawning {bin}: {e}"))?;

        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("{bin} exited with {}: {}", out.status, err.trim()));
        }
        let parsed: YtdlJson = serde_json::from_slice(&out.stdout)
            .map_err(|e| format!("Invalid JSON from {bin}: {e}"))?;

        if let Some(reqs) = parsed.requested_formats {
            let mut v_url = None;
            let mut a_url = None;
            for f in reqs {
                if let Some(u) = f.url {
                    let has_v = f.vcodec.as_deref().unwrap_or("none") != "none";
                    let has_a = f.acodec.as_deref().unwrap_or("none") != "none";
                    if has_v && v_url.is_none() {
                        v_url = Some(u);
                    } else if has_a && a_url.is_none() {
                        a_url = Some(u);
                    }
                }
            }
            if let Some(video_url) = v_url {
                return Ok(ResolvedMedia::Extracted {
                    title: parsed.title,
                    video_url,
                    audio_url: a_url,
                });
            }
        }

        if let Some(u) = parsed.url {
            return Ok(ResolvedMedia::Extracted {
                title: parsed.title,
                video_url: u,
                audio_url: None,
            });
        }

        Err(format!("{bin} returned no playable stream URLs"))
    })
}
