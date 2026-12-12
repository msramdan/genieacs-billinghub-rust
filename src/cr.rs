//! Connection Request client (ACS -> CPE "summon") with HTTP Digest / Basic auth.

use crate::util::{md5_hex, rand_hex};
use base64::Engine;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug)]
pub enum CrError {
    NoUrl,
    Unreachable(String),
    Auth(u16),
    Status(u16),
}

impl std::fmt::Display for CrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CrError::NoUrl => write!(f, "device has no ConnectionRequestURL"),
            CrError::Unreachable(e) => write!(f, "connection request failed: {e}"),
            CrError::Auth(s) => write!(f, "connection request rejected credentials (HTTP {s})"),
            CrError::Status(s) => write!(f, "connection request returned HTTP {s}"),
        }
    }
}

/// Parse `Digest realm="x", nonce="y", qop="auth"` into a map.
pub fn parse_challenge(h: &str) -> (String, HashMap<String, String>) {
    let h = h.trim();
    let (scheme, rest) = h.split_once(' ').unwrap_or((h, ""));
    let mut map = HashMap::new();
    let mut s = rest;
    while !s.is_empty() {
        s = s.trim_start_matches([',', ' ']);
        let Some(eq) = s.find('=') else { break };
        let key = s[..eq].trim().to_ascii_lowercase();
        s = &s[eq + 1..];
        let val;
        if let Some(stripped) = s.strip_prefix('"') {
            let end = stripped.find('"').unwrap_or(stripped.len());
            val = stripped[..end].to_string();
            s = stripped.get(end + 1..).unwrap_or("");
        } else {
            let end = s.find(',').unwrap_or(s.len());
            val = s[..end].trim().to_string();
            s = &s[end..];
        }
        map.insert(key, val);
    }
    (scheme.to_ascii_lowercase(), map)
}

/// Build a Digest Authorization header value (RFC 2617, MD5, qop=auth when offered).
pub fn digest_header(user: &str, pass: &str, method: &str, uri: &str, ch: &HashMap<String, String>) -> String {
    let realm = ch.get("realm").cloned().unwrap_or_default();
    let nonce = ch.get("nonce").cloned().unwrap_or_default();
    let ha1 = md5_hex(&format!("{user}:{realm}:{pass}"));
    let ha2 = md5_hex(&format!("{method}:{uri}"));
    let qop_auth = ch
        .get("qop")
        .map(|q| q.split(',').any(|x| x.trim() == "auth"))
        .unwrap_or(false);
    let mut h = format!(r#"Digest username="{user}", realm="{realm}", nonce="{nonce}", uri="{uri}""#);
    if qop_auth {
        let cnonce = rand_hex(8);
        let nc = "00000001";
        let resp = md5_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}"));
        h.push_str(&format!(r#", response="{resp}", qop=auth, nc={nc}, cnonce="{cnonce}""#));
    } else {
        let resp = md5_hex(&format!("{ha1}:{nonce}:{ha2}"));
        h.push_str(&format!(r#", response="{resp}""#));
    }
    if let Some(o) = ch.get("opaque") {
        h.push_str(&format!(r#", opaque="{o}""#));
    }
    h.push_str(", algorithm=MD5");
    h
}

fn uri_of(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => match u.query() {
            Some(q) => format!("{}?{}", u.path(), q),
            None => u.path().to_string(),
        },
        Err(_) => "/".into(),
    }
}

/// Send a connection request. Ok(status) on 200/204.
pub async fn connection_request(
    client: &reqwest::Client,
    url: &str,
    user: &str,
    pass: &str,
    timeout_ms: u64,
) -> Result<u16, CrError> {
    if url.is_empty() {
        return Err(CrError::NoUrl);
    }
    let to = Duration::from_millis(timeout_ms);
    let first = client
        .get(url)
        .timeout(to)
        .send()
        .await
        .map_err(|e| CrError::Unreachable(e.to_string()))?;
    let st = first.status().as_u16();
    if st == 200 || st == 204 {
        return Ok(st);
    }
    if st != 401 {
        return Err(CrError::Status(st));
    }
    let challenges: Vec<String> = first
        .headers()
        .get_all("www-authenticate")
        .iter()
        .filter_map(|v| v.to_str().ok().map(String::from))
        .collect();
    let digest = challenges.iter().find(|c| c.to_ascii_lowercase().starts_with("digest"));
    let auth = if let Some(d) = digest {
        let (_, map) = parse_challenge(d);
        digest_header(user, pass, "GET", &uri_of(url), &map)
    } else {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
        )
    };
    let second = client
        .get(url)
        .timeout(to)
        .header("Authorization", auth)
        .send()
        .await
        .map_err(|e| CrError::Unreachable(e.to_string()))?;
    let st = second.status().as_u16();
    match st {
        200 | 204 => Ok(st),
        401 | 403 => Err(CrError::Auth(st)),
        _ => Err(CrError::Status(st)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_huawei_challenge() {
        let (s, m) = parse_challenge(r#"Digest realm="HuaweiHomeGateway",nonce="abc123", qop="auth", algorithm="MD5""#);
        assert_eq!(s, "digest");
        assert_eq!(m["realm"], "HuaweiHomeGateway");
        assert_eq!(m["nonce"], "abc123");
        assert_eq!(m["qop"], "auth");
    }
    #[test]
    fn rfc2617_vector() {
        // RFC 2617 section 3.5 example without qop randomness: verify HA1/HA2 composition
        let mut m = HashMap::new();
        m.insert("realm".into(), "testrealm@host.com".into());
        m.insert("nonce".into(), "dcd98b7102dd2f0e8b11d0f600bfb0c093".into());
        let h = digest_header("Mufasa", "Circle Of Life", "GET", "/dir/index.html", &m);
        let ha1 = md5_hex("Mufasa:testrealm@host.com:Circle Of Life");
        let ha2 = md5_hex("GET:/dir/index.html");
        let expect = md5_hex(&format!("{ha1}:dcd98b7102dd2f0e8b11d0f600bfb0c093:{ha2}"));
        assert!(h.contains(&format!("response=\"{expect}\"")));
    }
}
