//! Shared, pure credential-name classification. No secret values are persisted or printed.
pub fn is_secret_name(name: &str) -> bool {
    let u = name.to_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD"].iter().any(|p| u.contains(p))
        || u.ends_with("PASS")
        || u == "DATABASE_URL"
        || u.ends_with("_DSN")
}

pub const MIN_SECRET_LEN: usize = 3;
pub fn looks_secret(name: &str, value: &str) -> bool {
    is_secret_name(name) && value.chars().count() >= MIN_SECRET_LEN
}

