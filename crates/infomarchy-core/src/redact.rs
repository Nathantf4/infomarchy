//! Credential redaction and UI string hygiene — a verbatim port of
//! `redactCredentials` / `safePrompt` / `uiString` in collector.ts.
//! Best-effort by design (the README says "redacted", not "guaranteed").
//!
//! Uses ASCII word boundaries `(?-u:\b)` throughout to match JavaScript's
//! RegExp `\b` (which treats non-ASCII letters as non-word characters so
//! secrets adjacent to CJK/accented text are still redacted).

use std::sync::LazyLock;

use regex::Regex;

struct Rule {
    re: Regex,
    rep: &'static str,
}

fn rule(pattern: &str, rep: &'static str) -> Rule {
    Rule { re: Regex::new(pattern).expect("static redaction regex"), rep }
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        // PEM private keys (to END marker or end of text).
        rule(
            r"-----BEGIN[^-]{0,40}PRIVATE KEY-----[\s\S]*?(?:-----END[^-]{0,40}PRIVATE KEY-----|$)",
            "[redacted private key]",
        ),
        // JWTs.
        rule(
            r"(?-u:\b)eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}(?-u:\b)",
            "eyJ[redacted]",
        ),
        // Authenticated URLs scheme://user:pass@
        rule(r#"(?i)((?-u:\b)[a-z][a-z0-9+.-]*://[^\s/:@"']+:)[^\s/@"']+@"#, "${1}[redacted]@"),
        // AWS access keys.
        rule(r"(?-u:\b)(AKIA|ASIA)[A-Z0-9]{16}(?-u:\b)", "${1}[redacted]"),
        // Google API keys.
        rule(r"(?-u:\b)(AIza)[A-Za-z0-9_-]{20,}(?-u:\b)", "${1}[redacted]"),
        // Slack tokens.
        rule(r"(?-u:\b)(xox[abprs]-)[A-Za-z0-9-]{10,}(?-u:\b)", "${1}[redacted]"),
        // ENV_STYLE_SECRET=value
        rule(
            r#"(?-u:\b)([A-Z][A-Z0-9_]*(?:SECRET|TOKEN|PASSWORD|PASSWD|API_KEY|APIKEY|PRIVATE_KEY|ACCESS_KEY|AUTH)[A-Z0-9_]*)(\s*=\s*)(?:"[^"]{4,}"|'[^']{4,}'|[^\s"']{4,})"#,
            "${1}${2}[redacted]",
        ),
        // Common token prefixes (keep the prefix).
        rule(
            r"(?i)(?-u:\b)(sk-(?:proj-|ant-)?|sk[_-](?:live|test)_|gh[opusr]_|github_pat_|xai-|glpat-|hf_|npm_|ntn_|crsr_)[A-Za-z0-9_-]{12,}(?-u:\b)",
            "${1}[redacted]",
        ),
        // Authorization headers.
        rule(
            r#"(?i)(?-u:\b)(authorization\s*:\s*(?:bearer|basic)\s+)[^\s"']+"#,
            "${1}[redacted]",
        ),
        // Credential CLI flags.
        rule(
            r#"(?i)(--(?:api[-_]?key|access[-_]?token|auth[-_]?token|token|password|passwd|secret))(?-u:\b)(\s+|=)(?:"[^"]*"|'[^']*'|[^\s"']+)"#,
            "${1}${2}[redacted]",
        ),
        // Labeled credentials ("password: hunter2").
        rule(
            r#"(?i)(?-u:\b)(api[_ -]?key|access[_ -]?token|auth[_ -]?token|token|password|passwd|secret)(?-u:\b)(\s*(?:is|=|:)\s*)(?:"[^"]+"|'[^']+'|[^\s"']+)"#,
            "${1}${2}[redacted]",
        ),
    ]
});

/// Apply every credential rule in order.
pub fn redact_credentials(value: &str) -> String {
    let mut s = value.to_owned();
    for r in RULES.iter() {
        if r.re.is_match(&s) {
            s = r.re.replace_all(&s, r.rep).into_owned();
        }
    }
    s
}

/// `safePrompt`: redact then cap at 140 chars.
pub fn safe_prompt(value: &str) -> String {
    truncate_chars(&redact_credentials(value), 140)
}

/// `uiString`: cap at `limit` chars and replace control chars with spaces.
pub fn ui_string(value: &str, limit: usize) -> String {
    value
        .chars()
        .take(limit)
        .map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f { ' ' } else { c })
        .collect()
}

/// Truncate to at most `n` Unicode scalar values.
pub fn truncate_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `/home/<user>/...` → `~/...` (strict prefix match only; never rewrites
/// `$HOME` inside another path such as `/mnt/hdd/home/nathan/proj`).
pub fn home_relative(path: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return path.to_owned();
    }
    if path == home {
        "~".to_owned()
    } else if let Some(rest) = path.strip_prefix(home).filter(|r| r.starts_with('/')) {
        format!("~{rest}")
    } else {
        path.to_owned()
    }
}

/// Privacy mode: keep only the first 4 words + " ···".
pub fn privacy_prompt(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() <= 4 {
        text.to_owned()
    } else {
        format!("{} ···", words[..4].join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_formats() {
        let r = redact_credentials("key sk-ant-abcdefghijklmnop123 and ghp_ABCDEFGHIJKLMNOP1234");
        assert!(r.contains("sk-ant-[redacted]") && r.contains("ghp_[redacted]"), "{r}");
        assert_eq!(redact_credentials("password: hunter2"), "password: [redacted]");
        assert_eq!(redact_credentials("OPENAI_API_KEY=abcdef12"), "OPENAI_API_KEY=[redacted]");
        assert_eq!(redact_credentials("https://u:pw@host/x"), "https://u:[redacted]@host/x");
        assert!(redact_credentials("--token abc").ends_with("[redacted]"));
        assert_eq!(redact_credentials("Authorization: Bearer xyz.abc"), "Authorization: Bearer [redacted]");
        assert_eq!(redact_credentials("plain text"), "plain text");
    }

    #[test]
    fn redacts_secrets_adjacent_to_non_ascii_letters() {
        // JS \b is ASCII-only; Rust regex must use (?-u:\b) so CJK/accented neighbors don't suppress redaction.
        assert_eq!(
            redact_credentials("密钥sk-ant-abcdefghijklmnop123"),
            "密钥sk-ant-[redacted]"
        );
        assert_eq!(
            redact_credentials("éghp_ABCDEFGHIJKLMNOP1234"),
            "éghp_[redacted]"
        );
        assert_eq!(
            redact_credentials("ghp_ABCDEFGHIJKLMNOP1234を使う"),
            "ghp_[redacted]を使う"
        );
        assert_eq!(
            redact_credentials("パスワードtoken: hunter2"),
            "パスワードtoken: [redacted]"
        );
        assert_eq!(
            redact_credentials("秘密AKIAIOSFODNN7EXAMPLE秘密"),
            "秘密AKIA[redacted]秘密"
        );
    }

    #[test]
    fn hygiene_helpers() {
        assert_eq!(ui_string("a\u{0}b\u{7f}c", 512), "a b c");
        assert_eq!(home_relative("/home/n/x", "/home/n"), "~/x");
        assert_eq!(home_relative("/home/n", "/home/n/"), "~");
        assert_eq!(home_relative("/home/nn/x", "/home/n"), "/home/nn/x");
        assert_eq!(
            home_relative("/mnt/hdd/home/nathan/proj", "/home/nathan"),
            "/mnt/hdd/home/nathan/proj"
        );
        assert_eq!(privacy_prompt("one two three four five"), "one two three four ···");
        assert_eq!(safe_prompt(&"x".repeat(300)).len(), 140);
    }
}
