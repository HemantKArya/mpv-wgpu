use crate::error::NetError;
use std::net::IpAddr;
use url::Url;

#[derive(Debug, Clone)]
enum NoProxyRule {
    Wildcard,
    Domain(String),
    Cidr { net: IpAddr, prefix: u8 },
}

/// Native proxy routing engine supporting HTTP, HTTPS, SOCKS5, and SOCKS5h (remote DNS
/// preventing VPN/Tor DNS leaks), plus domain and IPv4/IPv6 CIDR `NO_PROXY` rules.
#[derive(Debug, Clone, Default)]
pub struct ProxyEngine {
    proxy_url: Option<String>,
    rules: Vec<NoProxyRule>,
}

impl ProxyEngine {
    pub fn new(proxy_url: Option<String>, no_proxy: Option<String>) -> Result<Self, NetError> {
        let normalized_proxy = match proxy_url {
            Some(raw) if !raw.trim().is_empty() => {
                let parsed = Url::parse(raw.trim())
                    .map_err(|e| NetError::ProxyError(e.to_string()))?;
                match parsed.scheme() {
                    "http" | "https" | "socks5" | "socks5h" => Some(parsed.to_string()),
                    other => {
                        return Err(NetError::ProxyError(format!(
                            "unsupported proxy scheme: {other}"
                        )))
                    }
                }
            }
            _ => None,
        };

        let mut rules = Vec::new();
        for token in no_proxy.unwrap_or_default().split(',') {
            let t = token.trim().to_ascii_lowercase();
            if t.is_empty() {
                continue;
            }
            if t == "*" {
                rules.push(NoProxyRule::Wildcard);
            } else if let Some((ip_s, pfx_s)) = t.split_once('/') {
                if let (Ok(ip), Ok(pfx)) = (ip_s.parse::<IpAddr>(), pfx_s.parse::<u8>()) {
                    rules.push(NoProxyRule::Cidr { net: ip, prefix: pfx });
                    continue;
                }
                rules.push(NoProxyRule::Domain(t.trim_start_matches('.').to_string()));
            } else {
                rules.push(NoProxyRule::Domain(t.trim_start_matches('.').to_string()));
            }
        }

        Ok(Self {
            proxy_url: normalized_proxy,
            rules,
        })
    }

    pub fn from_env() -> Result<Self, NetError> {
        let proxy = std::env::var("HTTPS_PROXY")
            .or_else(|_| std::env::var("https_proxy"))
            .or_else(|_| std::env::var("HTTP_PROXY"))
            .or_else(|_| std::env::var("http_proxy"))
            .or_else(|_| std::env::var("ALL_PROXY"))
            .or_else(|_| std::env::var("all_proxy"))
            .ok();
        let no_proxy = std::env::var("NO_PROXY")
            .or_else(|_| std::env::var("no_proxy"))
            .ok();
        Self::new(proxy, no_proxy)
    }

    fn ip_in_cidr(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
        match (ip, net) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                if prefix == 0 {
                    return true;
                }
                if prefix > 32 {
                    return false;
                }
                let mask = u32::MAX.checked_shl(32 - prefix as u32).unwrap_or(0);
                (u32::from(a) & mask) == (u32::from(b) & mask)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                if prefix == 0 {
                    return true;
                }
                if prefix > 128 {
                    return false;
                }
                let mask = u128::MAX.checked_shl(128 - prefix as u32).unwrap_or(0);
                (u128::from(a) & mask) == (u128::from(b) & mask)
            }
            _ => false,
        }
    }

    pub fn should_bypass(&self, target_url: &str) -> bool {
        let Ok(parsed) = Url::parse(target_url) else {
            return false;
        };
        let Some(host) = parsed.host_str() else {
            return false;
        };
        let host_clean = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
        let parsed_ip = host_clean.parse::<IpAddr>().ok();

        for rule in &self.rules {
            match rule {
                NoProxyRule::Wildcard => return true,
                NoProxyRule::Cidr { net, prefix } => {
                    if let Some(ip) = parsed_ip {
                        if Self::ip_in_cidr(ip, *net, *prefix) {
                            return true;
                        }
                    }
                }
                NoProxyRule::Domain(dom) => {
                    if host_clean == *dom || host_clean.ends_with(&format!(".{dom}")) {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn resolve_for(&self, target_url: &str) -> Option<&str> {
        if self.should_bypass(target_url) {
            None
        } else {
            self.proxy_url.as_deref()
        }
    }

    pub(crate) fn is_configured(&self) -> bool {
        self.proxy_url.is_some()
    }

    /// Returns a log-safe representation of the proxy URL with credentials redacted.
    pub fn redacted_proxy(&self) -> Option<String> {
        self.proxy_url.as_ref().map(|raw| {
            if let Ok(mut u) = Url::parse(raw) {
                if u.password().is_some() {
                    let _ = u.set_password(Some("***"));
                }
                u.to_string()
            } else {
                "<invalid-proxy>".to_string()
            }
        })
    }
}
