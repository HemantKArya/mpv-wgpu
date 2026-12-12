use std::time::Duration;
use thiserror::Error;

/// Structured taxonomy of every network and streaming error so the retry engine
/// knows precisely whether to retry, downgrade HTTP/3 -> HTTP/2 -> HTTP/1.1,
/// honor `Retry-After`, or fail fast.
#[derive(Debug, Error)]
pub enum NetError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("DNS resolution failed: {0}")]
    DnsFailure(String),

    #[error("TLS handshake or certificate error: {message}")]
    TlsError { message: String, retryable: bool },

    #[error("connection timed out after {0:?}")]
    Timeout(Duration),

    #[error("connection reset or closed prematurely: {0}")]
    ConnectionReset(String),

    #[error("premature EOF at offset {offset} (expected {expected:?})")]
    PrematureEof { offset: u64, expected: Option<u64> },

    #[error("HTTP 429 rate limited (retry_after={retry_after:?})")]
    RateLimited { retry_after: Option<Duration> },

    #[error("transient HTTP {status} server error")]
    HttpTransient { status: u16 },

    #[error("fatal HTTP {status} client error: {message}")]
    HttpFatal { status: u16, message: String },

    #[error("HTTP 416 range not satisfiable at offset {offset}")]
    RangeNotSatisfiable { offset: u64 },

    #[error("server returned incompatible media bytes for offset {offset}")]
    InvalidRangeResponse { offset: u64 },

    #[error("proxy error: {0}")]
    ProxyError(String),

    #[error("HTTP/3 QUIC transport failure (eligible for protocol downgrade): {0}")]
    Http3Transport(String),

    #[error("decryption failed: {0}")]
    Crypto(String),

    #[error("max retries ({attempts}) exhausted: {last_error}")]
    RetriesExhausted { attempts: u32, last_error: String },
}

impl NetError {
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            NetError::DnsFailure(_)
                | NetError::TlsError { retryable: true, .. }
                | NetError::Timeout(_)
                | NetError::ConnectionReset(_)
                | NetError::PrematureEof { .. }
                | NetError::RateLimited { .. }
                | NetError::HttpTransient { .. }
                | NetError::Http3Transport(_)
        )
    }

    pub fn should_downgrade_protocol(&self) -> bool {
        matches!(self, NetError::Http3Transport(_))
    }

    pub fn retry_after_hint(&self) -> Option<Duration> {
        match self {
            NetError::RateLimited { retry_after } => *retry_after,
            _ => None,
        }
    }

    pub fn classify_reqwest(err: &reqwest::Error, timeout: Duration) -> Self {
        if err.is_timeout() {
            return NetError::Timeout(timeout);
        }
        let mut msg = err.to_string();
        if let Some(url) = err.url() {
            msg = msg.replace(url.as_str(), "[redacted URL]");
        }
        let lower = msg.to_ascii_lowercase();
        if lower.contains("quic") || lower.contains("h3") || lower.contains("udp") {
            return NetError::Http3Transport(msg);
        }
        if lower.contains("dns") || lower.contains("lookup address") || lower.contains("resolve") {
            return NetError::DnsFailure(msg);
        }
        if lower.contains("tls") || lower.contains("certificate") || lower.contains("ssl") {
            let fatal_cert = lower.contains("invalid") || lower.contains("expired") || lower.contains("unknown issuer");
            return NetError::TlsError {
                message: msg,
                retryable: !fatal_cert,
            };
        }
        if err.is_connect() || err.is_body() || err.is_request() {
            return NetError::ConnectionReset(msg);
        }
        NetError::ConnectionReset(msg)
    }

    pub fn classify_status(status: u16, retry_after: Option<Duration>, offset: u64) -> Option<Self> {
        match status {
            200..=299 => None,
            408 => Some(NetError::Timeout(Duration::from_secs(0))),
            416 => Some(NetError::RangeNotSatisfiable { offset }),
            429 => Some(NetError::RateLimited { retry_after }),
            500..=599 => Some(NetError::HttpTransient { status }),
            _ => Some(NetError::HttpFatal {
                status,
                message: format!("HTTP status {status}"),
            }),
        }
    }
}

/// Decorrelated jitter backoff (AWS Architecture style) with optional `Retry-After` floor.
pub fn compute_backoff(
    attempt: u32,
    base: Duration,
    max: Duration,
    retry_after: Option<Duration>,
) -> Duration {
    let exp = base.saturating_mul(1u32 << attempt.min(10));
    let capped = exp.min(max);
    let jitter_ms = if capped.as_millis() > 1 {
        let low = (capped.as_millis() / 2) as u64;
        let high = capped.as_millis() as u64;
        rand::random::<u64>() % (high - low + 1) + low
    } else {
        capped.as_millis() as u64
    };
    let computed = Duration::from_millis(jitter_ms);
    match retry_after {
        Some(ra) => computed.max(ra).min(max * 2),
        None => computed,
    }
}
