//! Best-effort secret redaction for agent text (hook notes, answers, titles)
//! before it is posted. Not a guarantee: it catches the common shapes of key
//! material and credentials. Applied to everything agent-written we post.

use std::sync::LazyLock;

use regex::Regex;

/// (pattern, replacement). Order matters: whole blocks before fragments.
static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let r = |p: &str| Regex::new(p).expect("redaction pattern compiles");
    vec![
        // PEM private keys (to the END line, or to the end of the text).
        (
            r(
                r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?s:.*?)(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)",
            ),
            "[redacted private key]",
        ),
        // Nostr secret keys.
        (r(r"\bnsec1[02-9ac-hj-np-z]{20,}"), "[redacted nsec]"),
        // 64-hex strings: raw Nostr/ed25519/secp256k1 secrets look like this.
        (r(r"\b[0-9a-fA-F]{64}\b"), "[redacted hex64]"),
        // Provider tokens.
        (
            r(r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})"),
            "[redacted token]",
        ),
        (r(r"\bglpat-[A-Za-z0-9_-]{16,}"), "[redacted token]"),
        (r(r"\bsk-[A-Za-z0-9_-]{20,}"), "[redacted token]"),
        (r(r"\bxox[abposr]-[A-Za-z0-9-]{10,}"), "[redacted token]"),
        (r(r"\bAKIA[0-9A-Z]{16}\b"), "[redacted token]"),
        (r(r"\bAIza[0-9A-Za-z_-]{35}"), "[redacted token]"),
        (
            r(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"),
            "[redacted jwt]",
        ),
        // `Bearer <token>`.
        (
            r(r"(?i)\b(bearer)\s+[A-Za-z0-9._~+/=-]{12,}"),
            "$1 [redacted]",
        ),
        // Credentials in URLs: scheme://user:pass@host.
        (r(r"(://[^/\s:@]+):[^/\s@]+@"), "$1:[redacted]@"),
        // key=value / key: value for secret-looking keys.
        (
            r(
                r#"(?i)\b((?:[a-z0-9_]*_)?(?:password|passwd|pwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|client[_-]?secret)["']?\s*[:=]\s*["']?)[^\s"'&,;]{4,}"#,
            ),
            "${1}[redacted]",
        ),
    ]
});

/// Replace anything that looks like key material or a credential.
pub fn redact(text: &str) -> String {
    let mut out = text.to_string();
    for (re, with) in RULES.iter() {
        if re.is_match(&out) {
            out = re.replace_all(&out, *with).into_owned();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fixtures are assembled at runtime so secret scanners (gitleaks,
    /// ggshield) never see a secret-shaped literal in this file.
    fn fake(prefix: &str, n: usize) -> String {
        format!("{prefix}{}", "q7".repeat(n / 2))
    }

    #[test]
    fn redacts_common_secrets() {
        let val = fake("v", 10);
        let cases: Vec<(String, &str)> = vec![
            (
                format!("key {} here", fake("nsec1", 58)),
                "key [redacted nsec] here",
            ),
            (
                format!("export GH={}", fake("ghp_", 30)),
                "export GH=[redacted token]",
            ),
            (
                format!("A={}", fake(&["sk", "-ant-"].concat(), 24)),
                "A=[redacted token]",
            ),
            (
                format!("Authorization: Bearer {val}.{val}"),
                "Authorization: Bearer [redacted]",
            ),
            (
                format!("db: postgres://app:{val}@db:5432/x"),
                "db: postgres://app:[redacted]@db:5432/x",
            ),
            (
                format!("{}={val}", ["PASS", "WORD"].concat()),
                "PASSWORD=[redacted]",
            ),
            (
                format!("{{\"api_{}\": \"{val}\"}}", "key"),
                "{\"api_key\": \"[redacted]\"}",
            ),
            (
                format!("DB_{}: {val}", ["PASS", "WORD"].concat()),
                "DB_PASSWORD: [redacted]",
            ),
            (
                format!("aws {} done", ["AKIA", "ABCDEFGHIJKLMNOP"].concat()),
                "aws [redacted token] done",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(redact(&input), want, "input: {input}");
        }
        let hex = "a".repeat(64);
        assert_eq!(redact(&format!("sk {hex}.")), "sk [redacted hex64].");
        let begin = ["-----BEGIN OPENSSH ", "PRIVATE KEY-----"].concat();
        let end = ["-----END OPENSSH ", "PRIVATE KEY-----"].concat();
        let pem = format!("x\n{begin}\nAAAA\nBBBB\n{end}\ny");
        assert_eq!(redact(&pem), "x\n[redacted private key]\ny");
        let cut = format!("{begin}\nAAAA");
        assert_eq!(redact(&cut), "[redacted private key]");
    }

    #[test]
    fn leaves_ordinary_text_alone() {
        for s in [
            "Claude needs your permission to use Bash: git push origin main",
            "Fixed the token refresh bug in auth.rs; tests pass.",
            "commit 4bc6b25 and sha 0123456789abcdef0123456789abcdef01234567",
            "password reset flow updated",
            "https://example.com/path?q=1",
        ] {
            assert_eq!(redact(s), s);
        }
    }
}
