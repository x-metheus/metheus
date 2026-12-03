//! Best-effort output redaction for credential-bearing tool calls.

use std::borrow::Cow;
use std::fmt::Write as _;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use zeroize::Zeroizing;

/// Finds exact matches for credentials and their common encodings.
pub struct Scrubber(Vec<Zeroizing<String>>);

impl Scrubber {
    /// Builds patterns for complete credential values.
    pub fn new(values: impl IntoIterator<Item = Zeroizing<String>>) -> Self {
        let mut patterns = Vec::new();
        for value in values {
            add_patterns(&mut patterns, value);
        }
        Self::from_patterns(patterns)
    }

    /// Also covers nonempty lines of multiline credentials and literal attachment paths.
    pub fn for_lines(
        values: impl IntoIterator<Item = Zeroizing<String>>,
        paths: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut patterns: Vec<_> = paths
            .into_iter()
            .filter(|path| !path.is_empty())
            .map(Zeroizing::new)
            .collect();
        for value in values {
            if value.contains('\n') {
                for line in value.lines().filter(|line| !line.is_empty()) {
                    add_patterns(&mut patterns, Zeroizing::new(line.to_owned()));
                }
            }
            add_patterns(&mut patterns, value);
        }
        Self::from_patterns(patterns)
    }

    fn from_patterns(mut patterns: Vec<Zeroizing<String>>) -> Self {
        patterns.sort_unstable_by(|left, right| {
            right.len().cmp(&left.len()).then_with(|| left.cmp(right))
        });
        patterns.dedup();
        Self(patterns)
    }

    /// Replaces known matches with `[redacted]`.
    pub fn redact(&self, text: &str) -> String {
        let mut text = Cow::Borrowed(text);
        for pattern in &self.0 {
            if text.contains(pattern.as_str()) {
                text = Cow::Owned(text.replace(pattern.as_str(), "[redacted]"));
            }
        }
        text.into_owned()
    }
}

fn add_patterns(patterns: &mut Vec<Zeroizing<String>>, value: Zeroizing<String>) {
    if value.is_empty() {
        return;
    }
    let form: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
    if form.contains('+') {
        patterns.push(Zeroizing::new(form.replace('+', "%20")));
    }
    patterns.push(Zeroizing::new(form));
    let mut encoded = Zeroizing::new(String::new());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(&mut *encoded, "%{byte:02X}");
        }
    }
    patterns.push(encoded);
    for encoder in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
        patterns.push(Zeroizing::new(encoder.encode(value.as_bytes())));
    }
    patterns.push(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_and_shell_redact_the_same_encodings() {
        let fixture = || [Zeroizing::new("toy *~?".to_owned())];
        let http = Scrubber::new(fixture());
        let shell = Scrubber::for_lines(fixture(), ["/private/fixture".to_owned()]);
        for text in [
            "toy *~?",
            "toy+*%7E%3F",
            "toy%20*%7E%3F",
            "toy%20%2A~%3F",
            "dG95ICp+Pw==",
            "dG95ICp-Pw",
        ] {
            for scrubber in [&http, &shell] {
                assert_eq!(
                    scrubber.redact(&format!("prefix {text} suffix")),
                    "prefix [redacted] suffix"
                );
            }
        }
        assert_eq!(shell.redact("/private/fixture"), "[redacted]");
    }
}
