//! Warn (never block) when a memory looks like it contains a secret.
//! Memories are committed to git, so a leaked key would spread to every clone.

/// Names of the secret kinds detected in `text`. Matching is deliberately
/// simple and token-based: no regex dependency, few false positives.
fn push(found: &mut Vec<&'static str>, k: &'static str) {
    if !found.contains(&k) {
        found.push(k);
    }
}

pub fn detect(text: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY") {
        push(&mut found, "private key");
    }
    for raw in text.split(|c: char| c.is_whitespace() || "\"'`,;()[]{}<>".contains(c)) {
        // Look at the value side of `key=value` / `key: value` too.
        let token = raw.rsplit(['=', ':']).next().unwrap_or(raw);
        let alnum = |s: &str| {
            s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        };
        if (token.starts_with("AKIA") || token.starts_with("ASIA"))
            && token.len() == 20
            && token
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            push(&mut found, "AWS access key");
        }
        for (prefix, min, name) in [
            ("ghp_", 30, "GitHub token"),
            ("gho_", 30, "GitHub token"),
            ("ghs_", 30, "GitHub token"),
            ("github_pat_", 30, "GitHub token"),
            ("glpat-", 20, "GitLab token"),
            ("xoxb-", 20, "Slack token"),
            ("xoxp-", 20, "Slack token"),
            ("sk-ant-", 30, "Anthropic API key"),
            ("sk-proj-", 30, "OpenAI API key"),
            ("sk_live_", 20, "Stripe key"),
            ("AIza", 35, "Google API key"),
        ] {
            if token.starts_with(prefix) && token.len() >= min && alnum(token) {
                push(&mut found, name);
            }
        }
        if token.starts_with("eyJ") && token.matches('.').count() == 2 && token.len() > 60 {
            push(&mut found, "JWT");
        }
    }
    // Generic `password=...` only when nothing more specific was found.
    if !found.is_empty() {
        return found;
    }
    let lower = text.to_ascii_lowercase();
    for key in [
        "password=",
        "password:",
        "passwd=",
        "secret=",
        "api_key=",
        "apikey=",
        "token=",
    ] {
        if let Some(i) = lower.find(key) {
            let value = lower[i + key.len()..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            if value.len() >= 8 && !value.starts_with('$') && !value.starts_with('<') {
                push(&mut found, "credential assignment");
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::detect;

    #[test]
    fn detects_common_secrets() {
        assert_eq!(
            detect("key AKIAABCDEFGHIJKLMNOP here"),
            vec!["AWS access key"]
        );
        assert_eq!(
            detect("GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            vec!["GitHub token"]
        );
        assert!(detect("-----BEGIN OPENSSH PRIVATE KEY-----\nabc").contains(&"private key"));
        assert!(detect("db password: hunter2hunter2").contains(&"credential assignment"));
        assert!(
            detect("use sk-ant-api03-aaaaaaaaaaaaaaaaaaaaaaaaaaaaa").contains(&"Anthropic API key")
        );
    }

    #[test]
    fn ignores_ordinary_text() {
        assert!(detect("Always use pnpm, never npm.").is_empty());
        assert!(detect("Set password=$DB_PASSWORD from the environment").is_empty());
        assert!(detect("token=<your token>").is_empty());
        assert!(detect("The AKIA prefix marks AWS keys").is_empty());
    }
}
