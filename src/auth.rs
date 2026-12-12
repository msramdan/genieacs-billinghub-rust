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
    PasswordHash::new(hash).map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok()).unwrap_or(false)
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
    fn roles() {
        let s = UiSession { user_id: 1, username: "a".into(), role: "operator".into(), exp: 0 };
        assert!(s.can("viewer") && s.can("operator") && !s.can("admin"));
        assert!(valid_username("noc.siang") && !valid_username("a b") && !valid_username("ab"));
    }
}
