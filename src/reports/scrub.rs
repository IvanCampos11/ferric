//! Second line of defence for report text. Clients already replace the home
//! folder, user name and secrets before sending; this removes the obvious
//! secrets again in case an older or buggy client didn't: bearer tokens,
//! passwords in URLs, `token=`-style parameters and long random strings.

const REDACTED: &str = "<redacted>";

/// Query/assignment keys whose values are secrets.
const SECRET_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "api_key",
    "apikey",
    "key",
    "secret",
    "password",
    "passwd",
    "sig",
    "signature",
    "x-amz-signature",
    "x-amz-credential",
];

pub fn scrub(text: &str) -> String {
    let text = scrub_bearer(text);
    let text = scrub_url_credentials(&text);
    let text = scrub_assignments(&text);
    scrub_long_tokens(&text)
}

/// `Bearer abc…` and `Authorization: …` keep the word, lose the value.
fn scrub_bearer(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let lower = line.to_ascii_lowercase();
        if let Some(at) = lower.find("authorization:") {
            out.push_str(&line[..at + "authorization:".len()]);
            out.push(' ');
            out.push_str(REDACTED);
            continue;
        }
        let mut rest = line;
        let mut rest_lower = lower.as_str();
        while let Some(at) = rest_lower.find("bearer ") {
            let start = at + "bearer ".len();
            out.push_str(&rest[..start]);
            let value_len = rest[start..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(rest.len() - start);
            if value_len > 0 {
                out.push_str(REDACTED);
            }
            rest = &rest[start + value_len..];
            rest_lower = &rest_lower[start + value_len..];
        }
        out.push_str(rest);
    }
    out
}

/// `https://user:pass@host` → `https://<redacted>@host`.
fn scrub_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let start = at + 3;
        out.push_str(&rest[..start]);
        let authority_end = rest[start..]
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .map_or(rest.len(), |end| start + end);
        let authority = &rest[start..authority_end];
        match authority.rfind('@') {
            Some(user_end) if user_end > 0 => {
                out.push_str(REDACTED);
                out.push_str(&authority[user_end..]);
            }
            _ => out.push_str(authority),
        }
        rest = &rest[authority_end..];
    }
    out.push_str(rest);
    out
}

/// `token=abc`, `password: abc`, `"api_key": "abc"` lose the value.
fn scrub_assignments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if !is_key_char(c) || (index > 0 && is_key_char(chars[index - 1])) {
            out.push(c);
            index += 1;
            continue;
        }
        let mut end = index;
        while end < chars.len() && is_key_char(chars[end]) {
            end += 1;
        }
        let key: String = chars[index..end].iter().collect();
        out.push_str(&key);
        index = end;
        if !SECRET_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
            continue;
        }
        // Optional closing quote of a JSON key, then `=` or `:`.
        let mut probe = index;
        if probe < chars.len() && (chars[probe] == '"' || chars[probe] == '\'') {
            probe += 1;
        }
        while probe < chars.len() && chars[probe] == ' ' {
            probe += 1;
        }
        if probe >= chars.len() || !(chars[probe] == '=' || chars[probe] == ':') {
            continue;
        }
        probe += 1;
        while probe < chars.len() && chars[probe] == ' ' {
            probe += 1;
        }
        let quote = chars
            .get(probe)
            .copied()
            .filter(|q| *q == '"' || *q == '\'');
        if quote.is_some() {
            probe += 1;
        }
        let mut value_end = probe;
        while value_end < chars.len() {
            let v = chars[value_end];
            let stop = match quote {
                Some(q) => v == q || v == '\n',
                None => v.is_whitespace() || matches!(v, '&' | ',' | ';' | '"' | '\'' | ')'),
            };
            if stop {
                break;
            }
            value_end += 1;
        }
        out.extend(&chars[index..probe]);
        if value_end > probe {
            out.push_str(REDACTED);
        }
        index = value_end;
    }
    out
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Runs of 40+ letters and digits (with both in them) look like tokens or
/// keys; Ferric's own client tokens are 64 hex digits.
fn scrub_long_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let digits = word.chars().any(|c| c.is_ascii_digit());
        let letters = word.chars().any(|c| c.is_ascii_alphabetic());
        if word.len() >= 40 && digits && letters {
            out.push_str(REDACTED);
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// One line of at most `max` characters, control characters as spaces.
pub fn one_line(text: &str, max: usize) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect();
    line.trim().to_string()
}

/// The last `max` bytes of `text`, starting at a line, marked when cut.
pub fn keep_tail(text: &str, max: usize) -> String {
    let text = text.replace('\0', "");
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    if let Some(newline) = text[start..].find('\n') {
        if newline + 1 < text.len() - start {
            start += newline + 1;
        }
    }
    format!("[earlier lines cut]\n{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_secrets() {
        assert_eq!(
            scrub("GET /x Authorization: Bearer abc123"),
            "GET /x Authorization: <redacted>"
        );
        assert_eq!(
            scrub("sent bearer abc.def to server"),
            "sent bearer <redacted> to server"
        );
        assert_eq!(
            scrub("fetch https://bob:hunter2@example.com/a?x=1&token=s3cr3t&y=2"),
            "fetch https://<redacted>@example.com/a?x=1&token=<redacted>&y=2"
        );
        assert_eq!(
            scrub(r#"{"api_key": "abc", "name": "x"} password=pw1 monkey=ok"#),
            r#"{"api_key": "<redacted>", "name": "x"} password=<redacted> monkey=ok"#
        );
        let token = "0123456789abcdef".repeat(4);
        assert_eq!(scrub(&format!("t {token} end")), "t <redacted> end");
    }

    #[test]
    fn leaves_normal_log_lines() {
        for line in [
            "ImportError: ~/x/_zstd.cpython-313-x86_64-linux-gnu.so: undefined symbol: ZSTD_defaultCLevel",
            "err:module:import_dll Library vulkan-1.dll not found",
            "keyboard layout: us; monkey=1",
            "see https://example.com/docs#key",
            "~/.local/share/Steam/compatibilitytools.d/Proton-9.20/files/lib/wine/x86_64-windows/kernel32.dll",
        ] {
            assert_eq!(scrub(line), line);
        }
    }

    #[test]
    fn tails_and_lines() {
        assert_eq!(one_line("a\nb\tc  ", 10), "a b c");
        assert_eq!(one_line("abcdef", 3), "abc");
        let log = "first line\nsecond line\nthird line\n";
        assert_eq!(keep_tail(log, 100), log);
        assert_eq!(keep_tail(log, 15), "[earlier lines cut]\nthird line\n");
        // Never splits a character.
        assert!(keep_tail(&"é".repeat(50), 15).ends_with('é'));
    }
}
