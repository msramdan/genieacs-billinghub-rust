use md5::{Digest, Md5};
use rand::Rng;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn parse_iso(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.timestamp_millis())
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
                .ok()
                .map(|d| d.and_utc().timestamp_millis())
        })
}

pub fn rand_hex(bytes: usize) -> String {
    let mut r = rand::thread_rng();
    (0..bytes).map(|_| format!("{:02x}", r.gen::<u8>())).collect()
}

pub fn md5_hex(s: &str) -> String {
    let mut h = Md5::new();
    h.update(s.as_bytes());
    format!("{:x}", h.finalize())
}

/// encodeURIComponent-compatible encoding, plus '-' -> %2D (same as GenieACS device ids).
pub fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || "_.!~*'()".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// GenieACS `generateDeviceId()` escaping: everything except alphanumerics and '_' becomes %XX.
fn device_id_part(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:X}", b));
        }
    }
    out
}

fn join_id(enc: fn(&str) -> String, oui: &str, product_class: &str, serial: &str) -> String {
    if product_class.is_empty() {
        format!("{}-{}", enc(oui), enc(serial))
    } else {
        format!("{}-{}-{}", enc(oui), enc(product_class), enc(serial))
    }
}

/// GenieACS device id: OUI-ProductClass-Serial (ProductClass omitted when empty), escaped exactly like
/// GenieACS so devices imported from it (and ids stored by billing apps) keep matching.
pub fn device_id(oui: &str, product_class: &str, serial: &str) -> String {
    join_id(device_id_part, oui, product_class, serial)
}

/// The id older billinghub-acs versions (<= 0.1.6) used: like `device_id` but leaving `.!~*'()` as is.
/// Differs only when one of those characters is present (e.g. "ZXHN F650(GPON ONU)").
pub fn legacy_device_id(oui: &str, product_class: &str, serial: &str) -> String {
    join_id(encode_component, oui, product_class, serial)
}

pub fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let h = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match h.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a raw query string into (key, value) pairs. Flags without '=' get an empty value.
pub fn parse_query(raw: Option<&str>) -> Vec<(String, String)> {
    let Some(raw) = raw else { return vec![] };
    raw.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (url_decode(k), url_decode(v)),
            None => (url_decode(p), String::new()),
        })
        .collect()
}

pub fn qget<'a>(q: &'a [(String, String)], key: &str) -> Option<&'a str> {
    q.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            _ => o.push(c),
        }
    }
    o
}

/// Constant-time-ish string comparison for secrets.
pub fn secure_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Check an HTTP Basic Authorization header against expected credentials.
pub fn basic_auth_ok(header: Option<&str>, user: &str, pass: &str) -> bool {
    use base64::Engine;
    let Some(h) = header else { return false };
    let Some(b64) = h.strip_prefix("Basic ").or_else(|| h.strip_prefix("basic ")) else {
        return false;
    };
    let Ok(dec) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
        return false;
    };
    let dec = String::from_utf8_lossy(&dec);
    match dec.split_once(':') {
        Some((u, p)) => secure_eq(u, user) && secure_eq(p, pass),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_id_matches_genieacs() {
        assert_eq!(device_id("B4E46B", "GM220-S", "ZICG27878015"), "B4E46B-GM220%2DS-ZICG27878015");
        assert_eq!(device_id("00259E", "", "ABC"), "00259E-ABC");
        // GenieACS escapes everything but [A-Za-z0-9_]
        assert_eq!(device_id("DC7137", "ZXHN F650(GPON ONU)", "3A865DC7137FEFD50"), "DC7137-ZXHN%20F650%28GPON%20ONU%29-3A865DC7137FEFD50");
        assert_eq!(device_id("00E0FC", "HG8245H.v2", "A_1"), "00E0FC-HG8245H%2Ev2-A_1");
        assert_eq!(legacy_device_id("DC7137", "ZXHN F650(GPON ONU)", "X"), "DC7137-ZXHN%20F650(GPON%20ONU)-X");
        assert_eq!(legacy_device_id("B4E46B", "GM220-S", "Z"), device_id("B4E46B", "GM220-S", "Z"));
    }
    #[test]
    fn query_parsing() {
        let q = parse_query(Some("connection_request&timeout=3000&query=%7B%22a%22%3A1%7D"));
        assert_eq!(qget(&q, "connection_request"), Some(""));
        assert_eq!(qget(&q, "timeout"), Some("3000"));
        assert_eq!(qget(&q, "query"), Some("{\"a\":1}"));
    }
}
