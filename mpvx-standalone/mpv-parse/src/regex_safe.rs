use regex::{Regex, RegexBuilder};

/// Linear-time `$O(n)$` regex wrapper preventing catastrophic backtracking (ReDoS)
/// in subtitle filters, auto-profiles, and playlist matchers.
pub struct SafeRegex(Regex);

impl SafeRegex {
    pub fn compile(pattern: &str) -> Result<Self, regex::Error> {
        let re = RegexBuilder::new(pattern)
            .size_limit(4 * 1024 * 1024)
            .dfa_size_limit(4 * 1024 * 1024)
            .build()?;
        Ok(Self(re))
    }

    #[inline]
    pub fn is_match(&self, text: &str) -> bool {
        self.0.is_match(text)
    }
}
