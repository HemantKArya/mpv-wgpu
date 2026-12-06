use regex::RegexSetBuilder;

/// Linear-time (`O(n)`), ReDoS-immune multi-pattern regex matcher using Rust `regex`.
pub struct MpvRegexSet {
    set: regex::RegexSet,
}

impl MpvRegexSet {
    pub fn compile(patterns: &[String]) -> Result<Self, String> {
        let mut builder = RegexSetBuilder::new(patterns);
        builder.case_insensitive(true).multi_line(true);
        let set = builder.build().map_err(|e| format!("{e}"))?;
        Ok(Self { set })
    }

    pub fn first_match(&self, text: &str) -> Option<usize> {
        self.set.matches(text).iter().next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redos_immune_matching() {
        let set = MpvRegexSet::compile(&[
            "^(a+)+$".to_string(),
            r"sponsor|advert".to_string(),
        ])
        .unwrap();
        let evil = format!("{}!", "a".repeat(5000));
        assert_eq!(set.first_match(&evil), None);
        assert_eq!(set.first_match("Brought to you by SponsorBot"), Some(1));
    }
}
