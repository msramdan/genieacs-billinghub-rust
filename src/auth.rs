//! UI accounts: argon2 password hashing, roles and login sessions.

use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use serde::Serialize;

pub const ROLES: &[&str] = &["admin", "operator", "viewer"];

/// viewer < operator < admin
pub fn level(role: &str) -> u8 {
    match role {
        "admin" => 2,
        "operator" => 1,
        _ => 0,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UiSession {
    pub user_id: i64,
    pub username: String,
    pub role: String,
    #[serde(skip)]
    pub exp: i64,
}

impl UiSession {
    pub fn can(&self, role: &str) -> bool {
        level(&self.role) >= level(role)
    }
}

pub fn hash_password(pw: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default().hash_password(pw.as_bytes(), &salt).expect("argon2 hash").to_string()
}

pub fn verify_password(pw: &str, hash: &str) -> bool {
    if let Some(rest) = hash.strip_prefix(GENIEACS_PREFIX) {
        return verify_genieacs(pw, rest);
    }
    PasswordHash::new(hash).map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok()).unwrap_or(false)
}

/// Prefix of a UI password hash imported from GenieACS: `genieacs-pbkdf2$<salt>$<hex hash>`.
/// GenieACS stores pbkdf2(password, salt as text, 10000 rounds, 128 bytes, sha512) in hex; the user's old
/// password keeps working and is re-hashed with argon2 on the first successful login.
pub const GENIEACS_PREFIX: &str = "genieacs-pbkdf2$";

pub fn genieacs_hash(salt: &str, hex_hash: &str) -> String {
    format!("{GENIEACS_PREFIX}{salt}${hex_hash}")
}

pub fn is_legacy_hash(hash: &str) -> bool {
    hash.starts_with(GENIEACS_PREFIX)
}

fn verify_genieacs(pw: &str, rest: &str) -> bool {
    let Some((salt, want)) = rest.split_once('$') else { return false };
    if want.len() != 256 || salt.is_empty() {
        return false;
    }
    let mut out = [0u8; 128];
    pbkdf2::pbkdf2_hmac::<sha2::Sha512>(pw.as_bytes(), salt.as_bytes(), 10_000, &mut out);
    let got: String = out.iter().map(|b| format!("{b:02x}")).collect();
    // constant-time compare
    got.bytes().zip(want.to_ascii_lowercase().bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// Username rules: 3-32 chars of letters, digits, . _ -
pub fn valid_username(u: &str) -> bool {
    (3..=32).contains(&u.len()) && u.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub fn valid_password(p: &str) -> Result<(), &'static str> {
    if p.chars().count() < 8 {
        return Err("Password minimal 8 karakter");
    }
    if p.len() > 128 {
        return Err("Password terlalu panjang");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hash_roundtrip() {
        let h = hash_password("rahasia-123");
        assert!(h.starts_with("$argon2"));
        assert!(verify_password("rahasia-123", &h));
        assert!(!verify_password("salah", &h));
        assert!(!verify_password("x", "not-a-hash"));
    }
    #[test]
    fn genieacs_imported_hash() {
        // pbkdf2-sha512, 10000 rounds, 128 bytes, salt used as text (as GenieACS does) - vector from Python hashlib
        let salt = "a1b2c3".repeat(10);
        let want = "44e1cd2c2d1b3b6a11bb5227382b4a4127bb874acfeb901ec0c500e86e98ce59805275f90d1d5db04084258f10a8617d9c6b7ce99fc976e657789df34d9f6bf87c327a9f8c79e265bf1634f62f9ec438d1088ef367e8b3b4ff51aec391ed5d1859f390d7d0c8341c35359a5faf08aee2be35959940de4922621ad10cc649660e";
        let h = genieacs_hash(&salt, want);
        assert!(is_legacy_hash(&h) && !is_legacy_hash(&hash_password("x")));
        assert!(verify_password("rahasia-123", &h));
        assert!(!verify_password("rahasia-124", &h));
        assert!(!verify_password("rahasia-123", &genieacs_hash(&salt, &want[..200])));
        assert!(!verify_password("rahasia-123", "genieacs-pbkdf2$nosep"));
    }
    #[test]
    fn roles() {
        let s = UiSession { user_id: 1, username: "a".into(), role: "operator".into(), exp: 0 };
        assert!(s.can("viewer") && s.can("operator") && !s.can("admin"));
        assert!(valid_username("noc.siang") && !valid_username("a b") && !valid_username("ab"));
    }
}
