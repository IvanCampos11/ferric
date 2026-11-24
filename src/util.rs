//! Small shared helpers: ids, tokens, time, slugs, path safety.

use rand::distributions::{Alphanumeric, DistString};
use rand::Rng;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

/// Current UTC time truncated to whole seconds, so stored timestamps all
/// share one textual format and compare correctly as strings in SQL.
pub fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .expect("0 is a valid nanosecond")
}

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

/// 256-bit random secret, hex encoded. Hand this to the user/client and store
/// only [`hash_token`] of it.
pub fn random_token() -> String {
    let bytes: [u8; 32] = rand::rngs::OsRng.gen();
    hex::encode(bytes)
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Human-typeable pairing code: 8 chars without look-alikes (no 0/O, 1/I/L).
/// Stored and compared without the dash.
pub fn user_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut rng = rand::rngs::OsRng;
    (0..8)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

pub fn normalize_user_code(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn format_user_code(code: &str) -> String {
    if code.len() == 8 {
        format!("{}-{}", &code[..4], &code[4..])
    } else {
        code.to_string()
    }
}

/// Short random suffix for de-duplicating slugs.
pub fn short_suffix() -> String {
    Alphanumeric
        .sample_string(&mut rand::thread_rng(), 6)
        .to_ascii_lowercase()
}

/// Turn arbitrary text into a URL slug: lowercase ASCII letters, digits and
/// single dashes. Returns `None` if nothing usable remains.
pub fn slugify(input: &str) -> Option<String> {
    let mut slug = String::with_capacity(input.len());
    for c in input.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if (c == '-' || c == '_' || c.is_whitespace() || c == '.' || c == ':')
            && !slug.is_empty()
            && !slug.ends_with('-')
        {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug.truncate(64);
    (!slug.is_empty()).then_some(slug)
}

/// True if `name` is a single, ordinary path component (no separators, no
/// `.`/`..`, no NUL). Used for folder names coming from forms.
pub fn is_safe_component(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

/// Human-readable byte size for templates.
pub fn format_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes.max(0) as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_normalizes() {
        assert_eq!(
            slugify("  My__Game  Alpha  ").as_deref(),
            Some("my-game-alpha")
        );
        assert_eq!(
            slugify("Half-Life 2: Episode One").as_deref(),
            Some("half-life-2-episode-one")
        );
        assert_eq!(slugify("___"), None);
        assert_eq!(slugify("ゲーム"), None);
    }

    #[test]
    fn safe_component_rejects_traversal() {
        assert!(is_safe_component("Game v1.0"));
        assert!(!is_safe_component(".."));
        assert!(!is_safe_component("a/b"));
        assert!(!is_safe_component("a\\b"));
        assert!(!is_safe_component(""));
    }

    #[test]
    fn tokens_are_unique_and_hash_is_stable() {
        let a = random_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, random_token());
        assert_eq!(hash_token(&a), hash_token(&a));
    }

    #[test]
    fn user_codes_round_trip() {
        let code = user_code();
        assert_eq!(code.len(), 8);
        assert_eq!(
            normalize_user_code(&format_user_code(&code).to_lowercase()),
            code
        );
    }

    #[test]
    fn now_has_no_fraction() {
        assert_eq!(now().nanosecond(), 0);
    }

    #[test]
    fn bytes_format() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
    }
}
