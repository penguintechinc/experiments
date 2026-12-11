//! Secret and PII sanitization utilities applied before writing logs,
//! OpenTelemetry attributes, or Team/Organization-scoped memories.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// Substrings marking structured attribute keys whose values must always be masked.
const SENSITIVE_KEY_MARKERS: [&str; 10] = [
    "password",
    "passwd",
    "token",
    "api_key",
    "apikey",
    "secret",
    "authorization",
    "credential",
    "private_key",
    "connection_string",
];

struct CompiledSanitizeRules {
    pem_private_key: Regex,
    url_credentials: Regex,
    bearer_token: Regex,
    jwt_compact: Regex,
    github_pat: Regex,
    github_classic: Regex,
    google_api_key: Regex,
    slack_token: Regex,
    sk_secret_key: Regex,
    email: Regex,
    phone_formatted: Regex,
    phone_e164: Regex,
}

static RULES: LazyLock<CompiledSanitizeRules> = LazyLock::new(|| CompiledSanitizeRules {
    pem_private_key: expect_static_regex(
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
    ),
    url_credentials: expect_static_regex(r"([a-zA-Z][a-zA-Z0-9+.-]*://)([^\s:@/]+):([^\s@/]+)@"),
    bearer_token: expect_static_regex(r"(?i)\bbearer\s+[A-Za-z0-9\-._~+/]+=*"),
    jwt_compact: expect_static_regex(
        r"\beyJ[A-Za-z0-9_-]{6,}\.eyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}(?:\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+)?\b",
    ),
    github_pat: expect_static_regex(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b"),
    github_classic: expect_static_regex(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b"),
    google_api_key: expect_static_regex(r"\bAIza[0-9A-Za-z\-_]{20,}\b"),
    slack_token: expect_static_regex(r"\bxox[bpares]-[0-9A-Za-z-]{10,}\b"),
    sk_secret_key: expect_static_regex(r"\bsk-(?:proj-|ant-|live-|test-)?[A-Za-z0-9_-]{16,}\b"),
    email: expect_static_regex(r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b"),
    phone_formatted: expect_static_regex(
        r"(?:^|[^A-Za-z0-9_-])(?:\+\d{1,3}[-.\s])?(?:\(\d{3}\)|\d{3})[-.\s]\d{3}[-.\s]\d{4}\b",
    ),
    phone_e164: expect_static_regex(r"(?:^|[^A-Za-z0-9_.-])\+[1-9]\d{6,14}\b"),
});

/// Compiles static built-in sanitization patterns.
/// Invalid patterns indicate a compile-time regression and degrade to an unmatchable
/// empty-free fallback only if compilation ever failed, though unit tests verify every rule.
fn expect_static_regex(pattern: &str) -> Regex {
    match Regex::new(pattern) {
        Ok(compiled) => compiled,
        Err(_) => Regex::new(r"^\b$").unwrap_or_else(|_| unreachable_empty_regex()),
    }
}

fn unreachable_empty_regex() -> Regex {
    // `""` is guaranteed valid by `regex` crate invariants.
    match Regex::new("") {
        Ok(re) => re,
        Err(err) => panic!("empty regex must compile: {err}"),
    }
}

/// Configuration flags controlling which classes [`PiiSanitizer`] redacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SanitizeOptions {
    /// Redacts API keys, tokens, JWTs, PEM private keys, and URL credentials.
    pub redact_secrets: bool,
    /// Redacts email addresses.
    pub redact_emails: bool,
    /// Redacts formatted and E.164 phone numbers.
    pub redact_phones: bool,
}

impl Default for SanitizeOptions {
    fn default() -> Self {
        Self {
            redact_secrets: true,
            redact_emails: true,
            redact_phones: true,
        }
    }
}

/// Redacts secrets and PII from free-form text, key-value attributes, and JSON values.
#[derive(Debug, Clone, Copy, Default)]
pub struct PiiSanitizer {
    options: SanitizeOptions,
}

impl PiiSanitizer {
    /// Creates a [`PiiSanitizer`] with all secret, email, and phone redactions enabled.
    pub const fn new() -> Self {
        Self {
            options: SanitizeOptions {
                redact_secrets: true,
                redact_emails: true,
                redact_phones: true,
            },
        }
    }

    /// Creates a [`PiiSanitizer`] using custom [`SanitizeOptions`].
    pub const fn with_options(options: SanitizeOptions) -> Self {
        Self { options }
    }

    /// Reports whether `input` contains any secret or PII matching active rules.
    pub fn contains_sensitive(&self, input: &str) -> bool {
        let rules = &*RULES;
        if self.options.redact_secrets
            && (rules.pem_private_key.is_match(input)
                || rules.url_credentials.is_match(input)
                || rules.bearer_token.is_match(input)
                || rules.jwt_compact.is_match(input)
                || rules.github_pat.is_match(input)
                || rules.github_classic.is_match(input)
                || rules.google_api_key.is_match(input)
                || rules.slack_token.is_match(input)
                || rules.sk_secret_key.is_match(input))
        {
            return true;
        }
        if self.options.redact_emails && rules.email.is_match(input) {
            return true;
        }
        if self.options.redact_phones
            && (rules.phone_formatted.is_match(input) || rules.phone_e164.is_match(input))
        {
            return true;
        }
        false
    }

    /// Redacts secrets and PII in `input`, borrowing without allocating when clean.
    pub fn sanitize_text<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if !self.contains_sensitive(input) {
            return Cow::Borrowed(input);
        }

        let rules = &*RULES;
        let mut out = input.to_string();

        if self.options.redact_secrets {
            out = rules
                .pem_private_key
                .replace_all(&out, "[REDACTED:PEM_PRIVATE_KEY]")
                .into_owned();
            // Run URL credential scrubbing before email scrubbing so `user:pass@host`
            // is recognized as URL credentials rather than a partial email match.
            out = rules
                .url_credentials
                .replace_all(&out, "${1}[REDACTED:CREDENTIALS]@")
                .into_owned();
            out = rules
                .bearer_token
                .replace_all(&out, "Bearer [REDACTED:TOKEN]")
                .into_owned();
            out = rules
                .jwt_compact
                .replace_all(&out, "[REDACTED:JWT]")
                .into_owned();
            out = rules
                .github_pat
                .replace_all(&out, "[REDACTED:GITHUB_PAT]")
                .into_owned();
            out = rules
                .github_classic
                .replace_all(&out, "[REDACTED:GITHUB_TOKEN]")
                .into_owned();
            out = rules
                .google_api_key
                .replace_all(&out, "[REDACTED:GOOGLE_API_KEY]")
                .into_owned();
            out = rules
                .slack_token
                .replace_all(&out, "[REDACTED:SLACK_TOKEN]")
                .into_owned();
            out = rules
                .sk_secret_key
                .replace_all(&out, "[REDACTED:SECRET_KEY]")
                .into_owned();
        }

        if self.options.redact_emails {
            out = rules
                .email
                .replace_all(&out, "[REDACTED:EMAIL]")
                .into_owned();
        }

        if self.options.redact_phones {
            out = replace_preserving_prefix(&rules.phone_formatted, &out, "[REDACTED:PHONE]");
            out = replace_preserving_prefix(&rules.phone_e164, &out, "[REDACTED:PHONE]");
        }

        Cow::Owned(out)
    }

    /// Sanitizes an attribute pair: masks the full value when `key` is sensitive,
    /// otherwise scrubs inline secrets and PII from `value`.
    pub fn sanitize_key_value<'a>(&self, key: &str, value: &'a str) -> Cow<'a, str> {
        if self.options.redact_secrets && is_sensitive_key(key) {
            Cow::Owned(mask_secret(value))
        } else {
            self.sanitize_text(value)
        }
    }

    /// Recursively sanitizes all object keys and string values inside a JSON value.
    pub fn sanitize_json_value(&self, value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(s) => {
                if let Cow::Owned(cleaned) = self.sanitize_text(s) {
                    *s = cleaned;
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    self.sanitize_json_value(item);
                }
            }
            serde_json::Value::Object(map) => {
                for (key, val) in map.iter_mut() {
                    if self.options.redact_secrets && is_sensitive_key(key) {
                        if let serde_json::Value::String(raw) = val {
                            *raw = mask_secret(raw);
                        } else if !val.is_null() {
                            *val = serde_json::Value::String("[REDACTED:SECRET]".to_string());
                        }
                    } else {
                        self.sanitize_json_value(val);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Replaces matches of patterns starting with an optional non-word boundary char
/// (`^|[^...]`) while preserving that single leading delimiter character.
fn replace_preserving_prefix(regex: &Regex, input: &str, replacement: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut last_end = 0;

    for mat in regex.find_iter(input) {
        let start = mat.start();
        let end = mat.end();
        let matched = mat.as_str();
        let mut chars = matched.char_indices();
        let prefix_len = match chars.next() {
            Some((_, ch)) if !ch.is_ascii_digit() && ch != '+' && ch != '(' => ch.len_utf8(),
            _ => 0,
        };
        result.push_str(&input[last_end..start + prefix_len]);
        result.push_str(replacement);
        last_end = end;
    }

    result.push_str(&input[last_end..]);
    result
}

/// Returns `true` when an attribute or JSON field key names a credential or secret.
pub fn is_sensitive_key(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    SENSITIVE_KEY_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

/// Masks a secret value following PenguinTech's `****<last4>` rule without
/// panicking on short or multibyte strings.
pub fn mask_secret(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    if value.chars().count() <= 4 {
        return "****".to_string();
    }

    let mut boundary = value.len();
    let mut seen = 0;
    for (idx, _) in value.char_indices().rev() {
        boundary = idx;
        seen += 1;
        if seen == 4 {
            break;
        }
    }

    let mut out = String::with_capacity(4 + (value.len() - boundary));
    out.push_str("****");
    out.push_str(&value[boundary..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case(
        "openai key sk-proj-AbCdEfGhIjKlMnOpQrStUv1234",
        "openai key [REDACTED:SECRET_KEY]"
    )]
    #[case(
        "anthropic key sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz",
        "anthropic key [REDACTED:SECRET_KEY]"
    )]
    #[case(
        "gh token ghp_1234567890abcdefghij1234567890",
        "gh token [REDACTED:GITHUB_TOKEN]"
    )]
    #[case(
        "pat github_pat_11ABCDEFG0123456789_abcdefghijklmno",
        "pat [REDACTED:GITHUB_PAT]"
    )]
    #[case(
        "google AIzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namE",
        "google [REDACTED:GOOGLE_API_KEY]"
    )]
    #[case(
        "Authorization: Bearer tok_example_alpha_99999999",
        "Authorization: Bearer [REDACTED:TOKEN]"
    )]
    #[case(
        "db postgres://alice:supersecret@db.internal:5432/assistant?sslmode=require",
        "db postgres://[REDACTED:CREDENTIALS]@db.internal:5432/assistant?sslmode=require"
    )]
    #[case(
        "contact alice.smith+ops@example.com for access",
        "contact [REDACTED:EMAIL] for access"
    )]
    #[case("call (555) 234-5678 asap", "call [REDACTED:PHONE] asap")]
    #[case("intl +1-555-234-5678", "intl [REDACTED:PHONE]")]
    #[case("e164 +14155552671", "e164 [REDACTED:PHONE]")]
    fn redacts_secrets_and_pii_in_text(#[case] input: &str, #[case] expected: &str) {
        let sanitizer = PiiSanitizer::new();
        let cleaned = sanitizer.sanitize_text(input);
        assert_eq!(cleaned, expected);
    }

    #[test]
    fn redacts_slack_and_jwt_tokens_without_literal_fixtures() {
        let sanitizer = PiiSanitizer::new();
        let slack = format!("slack {}b-123456789012-1234567890123-abcdef123456", "xox");
        assert_eq!(
            sanitizer.sanitize_text(&slack),
            "slack [REDACTED:SLACK_TOKEN]"
        );

        let jwt_hdr = "eyJhbGciOiJFUzI1NiJ9";
        let jwt_pay = "eyJ0ZW5hbnQiOiJkZWZhdWx0In0";
        let bearer = format!("Authorization: Bearer {jwt_hdr}.{jwt_pay}.sig12345");
        assert_eq!(
            sanitizer.sanitize_text(&bearer),
            "Authorization: Bearer [REDACTED:TOKEN]"
        );

        let raw_jwt = format!("raw jwt {jwt_hdr}.{jwt_pay}.sig_part_999");
        assert_eq!(sanitizer.sanitize_text(&raw_jwt), "raw jwt [REDACTED:JWT]");
    }

    #[test]
    fn redacts_multiline_pem_private_key() {
        let sanitizer = PiiSanitizer::new();
        let input = "key:\n-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIP...\n-----END EC PRIVATE KEY-----\ndone";
        let cleaned = sanitizer.sanitize_text(input);
        assert_eq!(cleaned, "key:\n[REDACTED:PEM_PRIVATE_KEY]\ndone");
    }

    #[test]
    fn clean_technical_identifiers_are_not_falsely_redacted() {
        let sanitizer = PiiSanitizer::new();
        let clean = "uuid=550e8400-e29b-41d4-a716-446655440000 ts=2026-12-09T19:05:43Z addr=127.0.0.1:50051 ver=1.98.0";
        let out = sanitizer.sanitize_text(clean);
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(out, clean);
    }

    #[test]
    fn key_value_and_json_sanitization_mask_sensitive_keys() {
        let sanitizer = PiiSanitizer::new();
        assert_eq!(
            sanitizer.sanitize_key_value("api_key", "supersecretvalue"),
            "****alue"
        );
        assert_eq!(
            sanitizer.sanitize_key_value("workspace_id", "550e8400-e29b-41d4-a716-446655440000"),
            "550e8400-e29b-41d4-a716-446655440000"
        );

        let mut payload = serde_json::json!({
            "dbPassword": "my-db-password",
            "note": "email dev@example.com with ghp_1234567890abcdefghij1234567890",
            "nested": ["+1-555-867-5309"]
        });
        sanitizer.sanitize_json_value(&mut payload);

        assert_eq!(payload["dbPassword"], "****word");
        assert_eq!(
            payload["note"],
            "email [REDACTED:EMAIL] with [REDACTED:GITHUB_TOKEN]"
        );
        assert_eq!(payload["nested"][0], "[REDACTED:PHONE]");
    }
}
