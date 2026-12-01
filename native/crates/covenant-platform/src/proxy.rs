//! Proxy resolution, URL parsing and Chromium session mirroring.
//!
//! Ported from `src/main/proxy.ts` and the SearXNG bypass rules in
//! `src/main/services/proxyDispatcher.ts` (`docs/rust-port/02-business-core-audit.md`
//! §3.11).
//!
//! Precedence is fixed:
//! `config.proxyUrl` → `OPENAI_PROXY_URL` → `HTTPS_PROXY` → `HTTP_PROXY`.
//! Empty or whitespace-only values never win. The resolved URL is used both for
//! HTTP clients and for Chromium's session proxy, whose rules require
//! `<scheme>=<host>:<port>;…` and a `<local>,localhost,127.0.0.1,[::1]` bypass.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};
use url::Url;

/// Chromium proxy bypass list used by the Electron session mirror.
pub const PROXY_BYPASS_RULES: &str = "<local>,localhost,127.0.0.1,[::1]";

/// Proxy-related environment values, injectable for tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyEnvironment {
    pub openai_proxy_url: Option<String>,
    pub https_proxy: Option<String>,
    pub http_proxy: Option<String>,
}

impl ProxyEnvironment {
    /// Reads the standard variables from the process environment.
    pub fn from_process() -> Self {
        Self {
            openai_proxy_url: std::env::var("OPENAI_PROXY_URL").ok(),
            https_proxy: std::env::var("HTTPS_PROXY").ok(),
            http_proxy: std::env::var("HTTP_PROXY").ok(),
        }
    }

    /// Builds the environment from a lookup function (case handling is the
    /// caller's responsibility; the process helper uses exact names).
    pub fn from_lookup<F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        Self {
            openai_proxy_url: lookup("OPENAI_PROXY_URL"),
            https_proxy: lookup("HTTPS_PROXY"),
            http_proxy: lookup("HTTP_PROXY"),
        }
    }
}

/// First non-empty trimmed proxy candidate.
pub fn resolve_proxy_url(
    config_proxy_url: Option<&str>,
    environment: &ProxyEnvironment,
) -> Option<String> {
    [
        config_proxy_url,
        environment.openai_proxy_url.as_deref(),
        environment.https_proxy.as_deref(),
        environment.http_proxy.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|candidate| !candidate.is_empty())
    .map(str::to_string)
}

/// Supported proxy schemes (http and https only, like the Electron source).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyScheme {
    Http,
    Https,
}

impl ProxyScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            ProxyScheme::Http => "http",
            ProxyScheme::Https => "https",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            ProxyScheme::Http => 80,
            ProxyScheme::Https => 443,
        }
    }
}

/// A parsed proxy endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyEndpoint {
    pub scheme: ProxyScheme,
    pub host: String,
    pub port: u16,
    /// Percent-decoded userinfo (empty when absent).
    pub username: String,
    pub password: String,
}

impl ProxyEndpoint {
    /// `host:port`, bracketing IPv6 literals.
    pub fn host_port(&self) -> String {
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{host}:{}", self.port)
    }

    pub fn has_credentials(&self) -> bool {
        !self.username.is_empty() || !self.password.is_empty()
    }
}

/// Why a proxy URL could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProxyUrlError {
    #[error("the proxy URL is empty")]
    Empty,
    #[error("the proxy URL is invalid")]
    Invalid,
    #[error("only http and https proxies are supported")]
    UnsupportedScheme,
    #[error("the proxy URL has no host")]
    MissingHost,
    #[error("the proxy port is invalid")]
    InvalidPort,
    #[error("the proxy credentials contain invalid percent encoding")]
    InvalidCredentials,
}

fn decode_component(raw: &str) -> Result<String, ProxyUrlError> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(ProxyUrlError::InvalidCredentials);
            }
            let high = (bytes[index + 1] as char)
                .to_digit(16)
                .ok_or(ProxyUrlError::InvalidCredentials)?;
            let low = (bytes[index + 2] as char)
                .to_digit(16)
                .ok_or(ProxyUrlError::InvalidCredentials)?;
            decoded.push((high * 16 + low) as u8);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| ProxyUrlError::InvalidCredentials)
}

/// Parses `http(s)://[user[:pass]@]host[:port]`.
///
/// Paths, queries and fragments are ignored, matching the TypeScript parser
/// which only reads protocol/hostname/port/username/password.
pub fn parse_proxy_url(raw: &str) -> Result<ProxyEndpoint, ProxyUrlError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProxyUrlError::Empty);
    }
    let parsed = Url::parse(trimmed).map_err(|_| ProxyUrlError::Invalid)?;
    let scheme = match parsed.scheme() {
        "http" => ProxyScheme::Http,
        "https" => ProxyScheme::Https,
        _ => return Err(ProxyUrlError::UnsupportedScheme),
    };
    let host = parsed.host_str().ok_or(ProxyUrlError::MissingHost)?;
    if host.is_empty() {
        return Err(ProxyUrlError::MissingHost);
    }
    let port = match parsed.port() {
        Some(0) => return Err(ProxyUrlError::InvalidPort),
        Some(port) => port,
        None => scheme.default_port(),
    };
    let username = decode_component(parsed.username())?;
    let password = decode_component(parsed.password().unwrap_or(""))?;
    Ok(ProxyEndpoint {
        scheme,
        host: host.to_string(),
        port,
        username,
        password,
    })
}

/// Chromium `proxyRules` for a parsed endpoint.
pub fn proxy_rules(endpoint: &ProxyEndpoint) -> String {
    let host_port = endpoint.host_port();
    format!("http={host_port};https={host_port}")
}

/// Credentials to answer Chromium's proxy authentication challenge with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyCredentials {
    pub username: String,
    pub password: String,
}

/// Session proxy state mirroring `applySessionProxy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionProxyConfig {
    /// No usable proxy: Chromium follows the system configuration.
    System,
    /// Fixed rules with the standard localhost bypass.
    Fixed {
        proxy_rules: String,
        bypass_rules: String,
    },
}

/// Full session-proxy decision, including optional credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionProxySetting {
    pub config: SessionProxyConfig,
    pub credentials: Option<ProxyCredentials>,
}

/// `applySessionProxy`: empty or invalid URLs fall back to system mode.
pub fn session_proxy_setting(raw: Option<&str>) -> SessionProxySetting {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return SessionProxySetting {
            config: SessionProxyConfig::System,
            credentials: None,
        };
    };
    match parse_proxy_url(raw) {
        Ok(endpoint) => {
            let credentials = endpoint.has_credentials().then(|| ProxyCredentials {
                username: endpoint.username.clone(),
                password: endpoint.password.clone(),
            });
            SessionProxySetting {
                config: SessionProxyConfig::Fixed {
                    proxy_rules: proxy_rules(&endpoint),
                    bypass_rules: PROXY_BYPASS_RULES.to_string(),
                },
                credentials,
            }
        }
        Err(_) => SessionProxySetting {
            config: SessionProxyConfig::System,
            credentials: None,
        },
    }
}

/// True for loopback, RFC 1918 and `.local` hosts used by self-hosted SearXNG.
///
/// The Electron source bypasses the proxy for `localhost`, `::1`, `.local`,
/// `127.*`, `10.*`, `192.168.*` and `172.16–31.*` unless the user disabled it.
pub fn is_local_host(host: &str) -> bool {
    let host = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    if host == "localhost"
        || host == "::1"
        || host == "0:0:0:0:0:0:0:1"
        || host.ends_with(".local")
    {
        return true;
    }
    match host.parse::<Ipv4Addr>() {
        Ok(address) => address.is_loopback() || address.is_private(),
        Err(_) => false,
    }
}

/// Whether a SearXNG/Wikipedia-style request to `host` should skip the proxy.
pub fn should_bypass_proxy(host: &str, allow_local_bypass: bool) -> bool {
    allow_local_bypass && is_local_host(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(openai: Option<&str>, https: Option<&str>, http: Option<&str>) -> ProxyEnvironment {
        ProxyEnvironment {
            openai_proxy_url: openai.map(str::to_string),
            https_proxy: https.map(str::to_string),
            http_proxy: http.map(str::to_string),
        }
    }

    #[test]
    fn config_proxy_wins_over_every_environment_variable() {
        let env = environment(Some("http://env-openai:1"), Some("http://env-https:2"), Some("http://env-http:3"));
        assert_eq!(
            resolve_proxy_url(Some("http://config:9"), &env).as_deref(),
            Some("http://config:9")
        );
    }

    #[test]
    fn environment_precedence_is_openai_then_https_then_http() {
        let env = environment(Some("http://openai:1"), Some("http://https:2"), Some("http://http:3"));
        assert_eq!(
            resolve_proxy_url(None, &env).as_deref(),
            Some("http://openai:1")
        );
        let env = environment(None, Some("http://https:2"), Some("http://http:3"));
        assert_eq!(
            resolve_proxy_url(None, &env).as_deref(),
            Some("http://https:2")
        );
        let env = environment(None, None, Some("http://http:3"));
        assert_eq!(resolve_proxy_url(None, &env).as_deref(), Some("http://http:3"));
    }

    #[test]
    fn blank_candidates_are_skipped_and_trimmed() {
        let env = environment(Some("   "), Some("  http://real:8080  "), Some("http://fallback:1"));
        assert_eq!(
            resolve_proxy_url(Some("  "), &env).as_deref(),
            Some("http://real:8080")
        );
        let empty = environment(None, None, None);
        assert_eq!(resolve_proxy_url(Some(""), &empty), None);
    }

    #[test]
    fn environments_can_be_built_from_a_lookup() {
        let env = ProxyEnvironment::from_lookup(|name| match name {
            "HTTPS_PROXY" => Some("http://lookup:1234".to_string()),
            _ => None,
        });
        assert_eq!(
            resolve_proxy_url(None, &env).as_deref(),
            Some("http://lookup:1234")
        );
    }

    #[test]
    fn parsing_applies_scheme_default_ports() {
        let http = parse_proxy_url("http://proxy.local").expect("http");
        assert_eq!(http.scheme, ProxyScheme::Http);
        assert_eq!(http.host, "proxy.local");
        assert_eq!(http.port, 80);

        let https = parse_proxy_url("HTTPS://proxy.local").expect("https");
        assert_eq!(https.scheme, ProxyScheme::Https);
        assert_eq!(https.port, 443);

        let explicit = parse_proxy_url("http://proxy.local:3128").expect("explicit");
        assert_eq!(explicit.port, 3128);
    }

    #[test]
    fn userinfo_is_percent_decoded() {
        let endpoint = parse_proxy_url("http://alice:p%40ss%3Aword@proxy.local:3128").expect("proxy");
        assert_eq!(endpoint.username, "alice");
        assert_eq!(endpoint.password, "p@ss:word");
        assert!(endpoint.has_credentials());

        let plain = parse_proxy_url("http://proxy.local:3128").expect("proxy");
        assert_eq!(plain.username, "");
        assert_eq!(plain.password, "");
        assert!(!plain.has_credentials());
    }

    #[test]
    fn unsupported_or_malformed_urls_are_rejected() {
        assert_eq!(parse_proxy_url(""), Err(ProxyUrlError::Empty));
        assert_eq!(
            parse_proxy_url("socks5://proxy.local:1080"),
            Err(ProxyUrlError::UnsupportedScheme)
        );
        assert_eq!(parse_proxy_url("not a url"), Err(ProxyUrlError::Invalid));
        assert!(matches!(
            parse_proxy_url("http://"),
            Err(ProxyUrlError::Invalid) | Err(ProxyUrlError::MissingHost)
        ));
        assert_eq!(
            parse_proxy_url("http://proxy.local:0"),
            Err(ProxyUrlError::InvalidPort)
        );
    }

    #[test]
    fn chromium_rules_match_the_electron_strings() {
        let endpoint = parse_proxy_url("https://proxy.local:8443").expect("proxy");
        assert_eq!(proxy_rules(&endpoint), "http=proxy.local:8443;https=proxy.local:8443");
        assert_eq!(PROXY_BYPASS_RULES, "<local>,localhost,127.0.0.1,[::1]");
    }

    #[test]
    fn ipv6_proxy_hosts_are_bracketed() {
        let endpoint = parse_proxy_url("http://[::1]:8080").expect("ipv6");
        assert!(endpoint.host.contains("::1"));
        assert_eq!(endpoint.host_port(), "[::1]:8080");
    }

    #[test]
    fn session_proxy_setting_switches_between_system_and_fixed() {
        let system = session_proxy_setting(None);
        assert_eq!(system.config, SessionProxyConfig::System);
        assert!(system.credentials.is_none());

        let fixed = session_proxy_setting(Some("http://user:pass@proxy.local:3128"));
        assert_eq!(
            fixed.config,
            SessionProxyConfig::Fixed {
                proxy_rules: "http=proxy.local:3128;https=proxy.local:3128".to_string(),
                bypass_rules: PROXY_BYPASS_RULES.to_string(),
            }
        );
        assert_eq!(
            fixed.credentials,
            Some(ProxyCredentials {
                username: "user".to_string(),
                password: "pass".to_string(),
            })
        );

        let invalid = session_proxy_setting(Some("socks5://proxy.local"));
        assert_eq!(invalid.config, SessionProxyConfig::System);
    }

    #[test]
    fn localhost_and_private_hosts_bypass_the_proxy() {
        for host in [
            "localhost",
            "LOCALHOST.",
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.42",
            "172.16.0.5",
            "172.31.255.255",
            "::1",
            "[::1]",
            "printer.local",
        ] {
            assert!(is_local_host(host), "{host} should be local");
        }
        for host in [
            "example.com",
            "8.8.8.8",
            "172.32.0.1",
            "192.169.0.1",
            "localhost.example.com",
        ] {
            assert!(!is_local_host(host), "{host} should not be local");
        }
    }

    #[test]
    fn local_bypass_can_be_disabled() {
        assert!(should_bypass_proxy("localhost", true));
        assert!(!should_bypass_proxy("localhost", false));
        assert!(!should_bypass_proxy("example.com", true));
    }
}
