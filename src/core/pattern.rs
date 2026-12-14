//! User-entered regular expressions, with the same behaviour as Qt's `QRegularExpression`.
//!
//! Patterns live in users' `.desktop` files and were run through PCRE2, so they may use
//! lookaround or backreferences (e.g. `xemu-(?!.*-dbg-).*-x86_64\.AppImage`). The `regex`
//! crate rejects those; `fancy-regex` accepts them. Like Qt, an invalid pattern is not an
//! error at match time: it simply never matches.
//!
//! Known small differences from PCRE2 (none of them affect the patterns seen so far):
//! `\d`/`\w` are Unicode-aware here, and `$` does not match before a trailing newline.

use fancy_regex::Regex;

#[derive(Debug, Clone)]
pub struct Pattern {
    source: String,
    regex: Option<Regex>,
}

impl Pattern {
    pub fn new(source: &str) -> Self {
        Self {
            source: source.to_string(),
            regex: Regex::new(source).ok(),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    pub fn is_empty(&self) -> bool {
        self.source.is_empty()
    }

    pub fn is_valid(&self) -> bool {
        self.regex.is_some()
    }

    /// Unanchored search, like `QRegularExpression::match(text).hasMatch()`.
    /// A runtime error (e.g. the backtrack limit) counts as no match.
    pub fn is_match(&self, text: &str) -> bool {
        self.regex
            .as_ref()
            .is_some_and(|re| re.is_match(text).unwrap_or(false))
    }

    /// Group `group` of the first match; `None` when there is no match. An unmatched group
    /// gives `Some("")`, as `QRegularExpressionMatch::captured()` returns an empty string.
    pub fn captured(&self, text: &str, group: usize) -> Option<String> {
        let caps = self.regex.as_ref()?.captures(text).ok()??;
        Some(
            caps.get(group)
                .map_or_else(String::new, |m| m.as_str().to_string()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every download/version/filter pattern from the built-in presets and real `.desktop` files.
    #[test]
    fn real_world_patterns_compile() {
        for p in [
            r".*\.AppImage",
            r"xemu-(?!.*-dbg-).*-x86_64\.AppImage",
            r".*_x86_64_linux\.AppImage",
            r".*x86_64\.AppImage",
            r"shadPS4QtLauncher-linux.*\.zip",
            r".*_linux64\.AppImage",
            r"Eden-Linux-.*-amd64-clang-pgo\.AppImage$",
            r"azahar\.AppImage",
            r".*amd64\.AppImage",
            r"shadPS4QtLauncher-(.*)",
            "true",
        ] {
            assert!(Pattern::new(p).is_valid(), "pattern should compile: {p}");
        }
    }

    #[test]
    fn lookahead_works() {
        let p = Pattern::new(r"xemu-(?!.*-dbg-).*-x86_64\.AppImage");
        assert!(p.is_match("https://example.com/xemu-0.8.140-x86_64.AppImage"));
        assert!(!p.is_match("https://example.com/xemu-0.8.140-dbg-x86_64.AppImage"));
    }

    #[test]
    fn backreference_works() {
        assert!(Pattern::new(r"(ab)\1").is_match("xxababxx"));
    }

    #[test]
    fn invalid_pattern_never_matches() {
        let p = Pattern::new("([unclosed");
        assert!(!p.is_valid());
        assert!(!p.is_match("anything"));
        assert_eq!(p.captured("anything", 0), None);
    }

    #[test]
    fn captured_groups() {
        let p = Pattern::new("shadPS4QtLauncher-(.*)");
        assert_eq!(
            p.captured("shadPS4QtLauncher-2026-12-12-588d2e3", 1)
                .as_deref(),
            Some("2026-12-12-588d2e3")
        );
        assert_eq!(Pattern::new("a(b)?").captured("a", 1).as_deref(), Some(""));
        assert_eq!(p.captured("nope", 1), None);
    }
}
