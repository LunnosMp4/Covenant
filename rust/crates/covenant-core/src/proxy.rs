//! Proxy resolution, ported from `src/main/proxy.ts` and the pure half of
//! `src/main/services/proxyDispatcher.ts`.
//!
//! Precedence is the whole point of this module: a configured proxy wins over
//! `OPENAI_PROXY_URL`, which wins over `HTTPS_PROXY`, which wins over
//! `HTTP_PROXY`. Everything below is pure — the caller reads the environment and
//! feeds it in through [`ProxyEnv`], so tests never touch process globals.

/// Chromium proxy bypass list mirrored onto the app session (`applySessionProxy`).
pub const PROXY_BYPASS_RULES: &str = "<local>,localhost,127.0.0.1,[::1]";
/// Bounded dispatcher cache (`MAX_CACHED_DISPATCHERS`).
pub const MAX_CACHED_PROXY_DISPATCHERS: usize = 8;
/// Schemes `parseProxyUrl` accepts.
pub const PROXY_SCHEMES: [&str; 2] = ["http", "https"];

/// The four environment variables `resolveOpenAIProxyUrl` consults, in order
/// after the configured value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyEnv {
    pub openai_proxy_url: Option<String>,
    pub https_proxy: Option<String>,
    pub http_proxy: Option<String>,
}

impl ProxyEnv {
    pub fn new(
        openai_proxy_url: Option<impl Into<String>>,
        https_proxy: Option<impl Into<String>>,
        http_proxy: Option<impl Into<String>>,
    ) -> Self {
        Self {
            openai_proxy_url: openai_proxy_url.map(Into::into),
            https_proxy: https_proxy.map(Into::into),
            http_proxy: http_proxy.map(Into::into),
        }
    }

    /// The candidates in precedence order, config first.
    fn candidates<'a>(&'a self, config_proxy_url: Option<&'a str>) -> [Option<&'a str>; 4] {
        [
            config_proxy_url,
            self.openai_proxy_url.as_deref(),
            self.https_proxy.as_deref(),
            self.http_proxy.as_deref(),
        ]
    }
}

/// `resolveOpenAIProxyUrl`: first non-empty trimmed candidate wins.
pub fn resolve_proxy_url(config_proxy_url: Option<&str>, env: &ProxyEnv) -> Option<String> {
    env.candidates(config_proxy_url)
        .into_iter()
        .find_map(|candidate| {
            candidate
                .map(str::trim)
                .filter(|trimmed| !trimmed.is_empty())
                .map(str::to_string)
        })
}

/// A parsed `http(s)://[user:pass@]host[:port]` proxy URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyEndpoint {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

impl ProxyEndpoint {
    /// `http=<host>:<port>;https=<host>:<port>`.
    pub fn proxy_rules(&self) -> String {
        let host_port = format!("{}:{}", self.host, self.port);
        format!("http={host_port};https={host_port}")
    }

    /// Chromium answers proxy auth through the `login` event only when a
    /// userinfo pair was supplied.
    pub fn has_credentials(&self) -> bool {
        !self.username.is_empty() || !self.password.is_empty()
    }
}

/// `parseProxyUrl`: only `http:`/`https:` survive; the port defaults to 443/80.
pub fn parse_proxy_url(raw: &str) -> Option<ProxyEndpoint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let url = url::Url::parse(trimmed).ok()?;
    if !PROXY_SCHEMES.contains(&url.scheme()) {
        return None;
    }
    let default_port = if url.scheme() == "https" { 443 } else { 80 };
    let port = url.port().unwrap_or(default_port);
    let host = url.host_str()?;
    // IPv6 hosts are bracketed by the UI and by Chromium's grader.
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    Some(ProxyEndpoint {
        host,
        port,
        username: percent_decode(url.username()),
        password: percent_decode(url.password().unwrap_or("")),
    })
}

/// Minimal `decodeURIComponent` for proxy credentials (`%40`, `%3A`, …).
///
/// Invalid escapes are passed through literally instead of failing the whole
/// URL, matching `decodeURIComponent`'s caller-visible behaviour closely enough
/// (the Electron code lets a malformed escape throw; here the proxy is simply
/// used verbatim).
fn percent_decode(value: &str) -> String {
    if !value.contains('%') {
        return value.to_string();
    }
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hi = (bytes[index + 1] as char).to_digit(16);
            let lo = (bytes[index + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Masks the password of a proxy URL so it can be logged or echoed.
///
/// Usernames are kept (they identify the account, they are not secret) and the
/// port is preserved. Malformed input is still redacted: the mask is computed
/// on the raw string, so a URL the parser rejects cannot leak a credential.
pub fn redact_proxy(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let authority_start = match trimmed.find("://") {
        Some(index) => index + 3,
        None => 0,
    };
    let Some(at_offset) = trimmed[authority_start..].find('@') else {
        return trimmed.to_string();
    };
    let at = authority_start + at_offset;
    let userinfo = &trimmed[authority_start..at];
    let masked_userinfo = match userinfo.split_once(':') {
        Some((user, _password)) => {
            let user = if user.is_empty() { "" } else { user };
            format!("{user}:***")
        }
        None => userinfo.to_string(),
    };
    format!(
        "{}{}@{}",
        &trimmed[..authority_start],
        masked_userinfo,
        &trimmed[at + 1..]
    )
}

/// Whether a host is on a loopback/private network (SearXNG local bypass).
pub fn is_private_host(host: &str) -> bool {
    let host = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    if host == "localhost" || host == "::1" || host == "0.0.0.0" || host.ends_with(".local") {
        return true;
    }
    if host.starts_with("127.") || host.starts_with("10.") || host.starts_with("192.168.") {
        return true;
    }
    if let Some(rest) = host.strip_prefix("172.") {
        if let Some(second) = rest.split('.').next() {
            if let Ok(octet) = second.parse::<u8>() {
                return (16..=31).contains(&octet);
            }
        }
    }
    false
}

/// `webSearchBypassProxyForLocal !== false && isPrivateHost(host)`.
pub fn should_bypass_proxy_for_local(config_bypass_for_local: bool, host: &str) -> bool {
    config_bypass_for_local && is_private_host(host)
}

/// Whether `url` is excluded by a `NO_PROXY`-style list.
///
/// Supported entry forms: `*` (everything), `host`, `.suffix`, `*.suffix`,
/// `host:port`, `[::1]` and bare IPv4 addresses. Matching is case-insensitive
/// and ignores surrounding whitespace, as `NO_PROXY` implementations do.
pub fn should_bypass_proxy(url: &str, no_proxy: Option<&str>) -> bool {
    let Some(list) = no_proxy else {
        return false;
    };
    if list.trim().is_empty() {
        return false;
    }
    let Some((host, port)) = host_and_port(url) else {
        return false;
    };
    // `Url::host_str` keeps the brackets around IPv6 literals; `NO_PROXY`
    // entries may or may not have them, so both sides are normalized bare.
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    list.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| no_proxy_entry_matches(entry, &host, port))
}

fn no_proxy_entry_matches(entry: &str, host: &str, port: Option<u16>) -> bool {
    let entry = entry.trim().to_ascii_lowercase();
    if entry == "*" {
        return true;
    }
    // A port suffix only narrows the rule: `proxy.local:8080`.
    let (entry_host, entry_port) = match entry.rsplit_once(':') {
        Some((candidate, port_text)) if port_text.chars().all(|ch| ch.is_ascii_digit()) => {
            match port_text.parse::<u16>() {
                Ok(port) => (candidate.to_string(), Some(port)),
                Err(_) => (entry.clone(), None),
            }
        }
        _ => (entry.clone(), None),
    };
    if let Some(entry_port) = entry_port {
        if port != Some(entry_port) {
            return false;
        }
    }
    let entry_host = entry_host.trim_matches(['[', ']']).to_string();
    if entry_host.is_empty() {
        return false;
    }
    if let Some(suffix) = entry_host.strip_prefix("*.") {
        return host == suffix || host.ends_with(&format!(".{suffix}"));
    }
    if let Some(suffix) = entry_host.strip_prefix('.') {
        return host == suffix || host.ends_with(&format!(".{suffix}"));
    }
    host == entry_host || host.ends_with(&format!(".{entry_host}"))
}

fn host_and_port(url: &str) -> Option<(String, Option<u16>)> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        let host = parsed.host_str()?.to_string();
        return Some((host, parsed.port()));
    }
    // Accept a bare `host:port` / `host` value too, so callers can ask about a
    // candidate host before a URL exists.
    let (host, port) = match trimmed.rsplit_once(':') {
        Some((host, port_text)) => match port_text.parse::<u16>() {
            Ok(port) => (host.to_string(), Some(port)),
            Err(_) => (trimmed.to_string(), None),
        },
        None => (trimmed.to_string(), None),
    };
    let host = host.trim_end_matches('/').to_string();
    if host.is_empty() {
        None
    } else {
        Some((host, port))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_is_config_then_env_order() {
        let env = ProxyEnv::new(
            Some("http://openai-proxy:1"),
            Some("http://https-proxy:2"),
            Some("http://http-proxy:3"),
        );
        assert_eq!(
            resolve_proxy_url(Some(" http://config:9 "), &env).as_deref(),
            Some("http://config:9")
        );
        assert_eq!(
            resolve_proxy_url(Some("   "), &env).as_deref(),
            Some("http://openai-proxy:1")
        );
        assert_eq!(
            resolve_proxy_url(None, &env).as_deref(),
            Some("http://openai-proxy:1")
        );

        let only_https = ProxyEnv::new(
            None::<String>,
            Some("http://https-proxy:2"),
            Some("http://http-proxy:3"),
        );
        assert_eq!(
            resolve_proxy_url(None, &only_https).as_deref(),
            Some("http://https-proxy:2")
        );

        let only_http = ProxyEnv::new(None::<String>, None::<String>, Some("http://http-proxy:3"));
        assert_eq!(
            resolve_proxy_url(None, &only_http).as_deref(),
            Some("http://http-proxy:3")
        );

        assert_eq!(resolve_proxy_url(None, &ProxyEnv::default()), None);
        assert_eq!(resolve_proxy_url(Some("  "), &ProxyEnv::default()), None);
    }

    #[test]
    fn proxy_urls_parse_into_session_rules() {
        let endpoint = parse_proxy_url("https://user:p%40ss@proxy.test").unwrap();
        assert_eq!(endpoint.host, "proxy.test");
        assert_eq!(endpoint.port, 443);
        assert_eq!(endpoint.username, "user");
        assert_eq!(endpoint.password, "p@ss");
        assert!(endpoint.has_credentials());
        assert_eq!(
            endpoint.proxy_rules(),
            "http=proxy.test:443;https=proxy.test:443"
        );

        let plain = parse_proxy_url("http://127.0.0.1:8080").unwrap();
        assert_eq!(plain.port, 8080);
        assert!(!plain.has_credentials());
        assert_eq!(
            plain.proxy_rules(),
            "http=127.0.0.1:8080;https=127.0.0.1:8080"
        );

        assert!(parse_proxy_url("socks5://proxy:1080").is_none());
        assert!(parse_proxy_url("").is_none());
        assert!(parse_proxy_url("not a url").is_none());
    }

    #[test]
    fn redaction_masks_only_the_password() {
        assert_eq!(
            redact_proxy("http://user:secret@proxy:8080"),
            "http://user:***@proxy:8080"
        );
        assert_eq!(
            redact_proxy("https://user:p%40ss@proxy.test"),
            "https://user:***@proxy.test"
        );
        assert_eq!(
            redact_proxy("http://user@proxy:8080"),
            "http://user@proxy:8080"
        );
        assert_eq!(redact_proxy("http://proxy:8080"), "http://proxy:8080");
        assert_eq!(redact_proxy(""), "");
        assert_eq!(redact_proxy("user:secret@proxy"), "user:***@proxy");
    }

    #[test]
    fn no_proxy_matching_handles_suffixes_ports_and_wildcards() {
        assert!(!should_bypass_proxy("https://api.test/x", None));
        assert!(!should_bypass_proxy("https://api.test/x", Some("   ")));
        assert!(should_bypass_proxy("https://api.test/x", Some("*")));
        assert!(should_bypass_proxy("https://api.test/x", Some("api.test")));
        assert!(should_bypass_proxy("https://api.test/x", Some(".test")));
        assert!(should_bypass_proxy("https://api.test/x", Some("*.test")));
        assert!(!should_bypass_proxy("https://api.test/x", Some(".other")));
        assert!(should_bypass_proxy(
            "https://api.test:8443/x",
            Some("api.test:8443")
        ));
        assert!(!should_bypass_proxy(
            "https://api.test:8443/x",
            Some("api.test:9999")
        ));
        assert!(should_bypass_proxy(
            "http://localhost:3000/",
            Some("localhost")
        ));
        assert!(should_bypass_proxy("http://[::1]:3000/", Some("[::1]")));
        // Several entries, mixed spacing and case.
        assert!(should_bypass_proxy(
            "https://Api.Test/x",
            Some("  example.com , API.TEST , other ")
        ));
        assert!(should_bypass_proxy("api.test", Some("api.test")));
        assert!(!should_bypass_proxy("", Some("api.test")));
    }

    #[test]
    fn private_hosts_cover_the_searxng_bypass_list() {
        for host in [
            "localhost",
            "LOCALHOST",
            "::1",
            "[::1]",
            "127.0.0.1",
            "127.1.2.3",
            "10.0.0.5",
            "192.168.1.50",
            "172.16.0.1",
            "172.31.255.255",
            "searxng.local",
        ] {
            assert!(is_private_host(host), "{host} should be private");
        }
        for host in [
            "8.8.8.8",
            "172.32.0.1",
            "172.15.0.1",
            "searxng.example.com",
            "0.0.0.0.test",
            "",
        ] {
            assert!(!is_private_host(host), "{host} should be public");
        }
        assert!(should_bypass_proxy_for_local(true, "127.0.0.1"));
        assert!(!should_bypass_proxy_for_local(false, "127.0.0.1"));
        assert!(!should_bypass_proxy_for_local(true, "example.com"));
    }
}
