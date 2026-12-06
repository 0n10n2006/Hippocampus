//! Path scopes: a memory applies to the files its `scope` globs match.

/// Match a glob against a repo-relative path. Supports `**` (any number of
/// directories), `*` (anything but `/`) and `?` (one character but `/`).
pub fn matches(pattern: &str, path: &str) -> bool {
    let path = path.trim_start_matches("./").replace('\\', "/");
    let pattern = pattern.trim_start_matches("./");
    glob(pattern.as_bytes(), path.as_bytes())
}

fn glob(p: &[u8], s: &[u8]) -> bool {
    match p {
        [] => s.is_empty(),
        [b'*', b'*', b'/', rest @ ..] => {
            // `**/` matches zero or more whole directories.
            glob(rest, s)
                || s.iter()
                    .enumerate()
                    .any(|(i, c)| *c == b'/' && glob(rest, &s[i + 1..]))
        }
        [b'*', b'*', rest @ ..] => (0..=s.len()).any(|i| glob(rest, &s[i..])),
        [b'*', rest @ ..] => {
            for i in 0..=s.len() {
                if glob(rest, &s[i..]) {
                    return true;
                }
                if i < s.len() && s[i] == b'/' {
                    break;
                }
            }
            false
        }
        [b'?', rest @ ..] => !s.is_empty() && s[0] != b'/' && glob(rest, &s[1..]),
        [c, rest @ ..] => !s.is_empty() && s[0] == *c && glob(rest, &s[1..]),
    }
}

/// Whether any of a memory's scopes covers `path`.
pub fn applies(scopes: &[String], path: &str) -> bool {
    scopes.is_empty() || scopes.iter().any(|g| matches(g, path))
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn globs() {
        assert!(matches("**/*", "src/a/b.rs"));
        assert!(matches("**/*", "README.md"));
        assert!(matches("src/**/*.rs", "src/a/b.rs"));
        assert!(matches("src/**/*.rs", "src/b.rs"));
        assert!(!matches("src/**/*.rs", "tests/b.rs"));
        assert!(matches("migrations/*", "migrations/001.sql"));
        assert!(!matches("migrations/*", "migrations/old/001.sql"));
        assert!(matches("billing/**", "billing/state.rs"));
        assert!(matches("*.toml", "Cargo.toml"));
        assert!(!matches("*.toml", "a/Cargo.toml"));
        assert!(matches("src/?.rs", "src/a.rs"));
        assert!(matches("./src/**", "src/x"));
    }
}
