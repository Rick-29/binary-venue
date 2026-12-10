//! Bearer tokens and scopes (spec §5).
//!
//! A token authenticates the CLIENT to this server. It is not the
//! platform credential (the SSID), which travels inside `connect`.
//! Tokens are never logged; only scope lists leave this module.

use std::collections::HashMap;

use crate::protocol::scope;

pub struct Tokens {
    tokens: HashMap<String, Vec<&'static str>>,
    /// `--no-auth`: every session gets every scope. Loopback only.
    pub open: bool,
}

impl Tokens {
    pub fn open() -> Tokens {
        Tokens { tokens: HashMap::new(), open: true }
    }

    /// Parses `--token` values: `tok` (all scopes) or `tok:scope,scope`.
    /// Splitting on the FIRST `:` keeps scopes like `market:read` whole.
    pub fn from_specs(specs: &[String]) -> Result<Tokens, String> {
        let mut tokens = HashMap::new();
        for spec in specs {
            let (token, scopes) = spec.split_once(':').unwrap_or((spec, ""));
            if token.is_empty() {
                return Err("--token: a token must not be empty".into());
            }
            let mut granted = Vec::new();
            for s in scopes.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let known = scope::ALL.iter().find(|k| **k == s);
                granted.push(
                    *known.ok_or_else(|| format!("--token: unknown scope `{s}` (known: {})", scope::ALL.join(", ")))?,
                );
            }
            if granted.is_empty() {
                granted = scope::ALL.to_vec();
            }
            tokens.insert(token.to_string(), granted);
        }
        Ok(Tokens { tokens, open: false })
    }

    /// How many tokens are configured (for the startup log; never the tokens).
    pub fn count(&self) -> usize {
        self.tokens.len()
    }

    /// The scopes a presented token grants; `None` = unauthorized.
    pub fn scopes_for(&self, token: Option<&str>) -> Option<Vec<&'static str>> {
        if self.open {
            return Some(scope::ALL.to_vec());
        }
        self.tokens.get(token?).cloned()
    }
}

/// The token specs in a `--token-file`: one `TOKEN[:SCOPES]` per line.
/// Blank lines and lines starting with `#` are skipped.
pub fn specs_from_file(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect()
}

/// `Authorization: Bearer x` → `x`.
pub fn bearer(header: Option<&str>) -> Option<String> {
    let rest = header?.trim().strip_prefix("Bearer ")?.trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_specs_grant_scopes() {
        let t = Tokens::from_specs(&["all".into(), "ro:market:read".into(), "rt:market:read,trade".into()]).unwrap();
        assert_eq!(t.scopes_for(Some("all")).unwrap().len(), 3);
        assert_eq!(t.scopes_for(Some("ro")).unwrap(), vec!["market:read"]);
        assert_eq!(t.scopes_for(Some("rt")).unwrap(), vec!["market:read", "trade"]);
        assert!(t.scopes_for(Some("nope")).is_none() && t.scopes_for(None).is_none());
        assert!(Tokens::from_specs(&["x:bogus".into()]).is_err());
        assert_eq!(bearer(Some("Bearer abc")).as_deref(), Some("abc"));
        assert!(bearer(Some("Basic abc")).is_none());
    }

    #[test]
    fn token_files_skip_comments_and_blanks() {
        let specs = specs_from_file("# dashboard\nro-7f3a:market:read\n\n  bot-c91e  \r\n");
        assert_eq!(specs, ["ro-7f3a:market:read", "bot-c91e"]);
    }
}
