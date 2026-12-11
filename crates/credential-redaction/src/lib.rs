//! Best-effort output redaction for credential-bearing tool calls.

use std::borrow::Cow;
use std::fmt::{self, Write as _};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use zeroize::{Zeroize, Zeroizing};

/// Provider credential variables excluded from Shell processes on the daemon and desktop.
pub const PROVIDER_CREDENTIAL_ENV: [&str; 4] = [
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "BRAVE_API_KEY",
    "TAVILY_API_KEY",
];

/// Finds credentials and their common encodings in tool output.
#[derive(Default)]
pub struct Scrubber {
    literal: Vec<Zeroizing<String>>,
    url: Vec<Zeroizing<String>>,
}

impl fmt::Debug for Scrubber {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Scrubber")
    }
}

impl Scrubber {
    /// Builds patterns for complete credential values.
    pub fn new(values: impl IntoIterator<Item = Zeroizing<String>>) -> Self {
        let mut scrubber = Self::default();
        for value in values {
            scrubber.add(value);
        }
        scrubber.finish()
    }

    /// Also covers nonempty lines of multiline credentials and literal attachment paths.
    pub fn for_lines(
        values: impl IntoIterator<Item = Zeroizing<String>>,
        paths: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut scrubber = Self {
            literal: paths
                .into_iter()
                .filter(|path| !path.is_empty())
                .map(Zeroizing::new)
                .collect(),
            url: Vec::new(),
        };
        for value in values {
            if value.contains('\n') {
                for line in value.lines().filter(|line| !line.is_empty()) {
                    scrubber.add(Zeroizing::new(line.to_owned()));
                }
            }
            scrubber.add(value);
        }
        scrubber.finish()
    }

    fn finish(mut self) -> Self {
        for patterns in [&mut self.literal, &mut self.url] {
            patterns.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));
            patterns.dedup();
        }
        self
    }

    fn add(&mut self, value: Zeroizing<String>) {
        if value.is_empty() {
            return;
        }
        let form: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
        if form.contains('+') {
            self.url.push(Zeroizing::new(form.replace('+', "%20")));
        }
        self.url.push(Zeroizing::new(form));
        let mut encoded = Zeroizing::new(String::new());
        for byte in value.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                encoded.push(char::from(byte));
            } else {
                let _ = write!(&mut *encoded, "%{byte:02X}");
            }
        }
        self.url.push(encoded);
        for encoder in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
            self.literal
                .push(Zeroizing::new(encoder.encode(value.as_bytes())));
        }
        self.literal.push(value);
    }

    /// Replaces known matches with `[redacted]`.
    pub fn redact(&self, text: &str) -> String {
        let mut covered = None;
        mark_matches(&mut covered, text, &self.literal);
        if !self.url.is_empty() {
            let normalized = normalize_percent_escapes(text);
            let encoded = std::str::from_utf8(&normalized).expect("only ASCII hex digits change");
            mark_matches(&mut covered, encoded, &self.url);
            if let Cow::Owned(mut bytes) = normalized {
                bytes.zeroize();
            }
        }
        let Some(covered) = covered else {
            return text.to_owned();
        };
        let mut result = String::with_capacity(text.len());
        let mut start = 0;
        for run in covered.chunk_by(|left, right| left == right) {
            let end = start + run.len();
            if run[0] {
                result.push_str("[redacted]");
            } else {
                result.push_str(&text[start..end]);
            }
            start = end;
        }
        result
    }
}

fn mark_matches(covered: &mut Option<Vec<bool>>, text: &str, patterns: &[Zeroizing<String>]) {
    for pattern in patterns {
        for (start, _) in text.match_indices(pattern.as_str()) {
            covered.get_or_insert_with(|| vec![false; text.len()])[start..start + pattern.len()]
                .fill(true);
        }
    }
}

fn normalize_percent_escapes(text: &str) -> Cow<'_, [u8]> {
    let bytes = text.as_bytes();
    let mut normalized = Cow::Borrowed(bytes);
    for (start, triple) in bytes.windows(3).enumerate() {
        let [b'%', first, second] = triple else {
            continue;
        };
        if first.is_ascii_hexdigit()
            && second.is_ascii_hexdigit()
            && (first.is_ascii_lowercase() || second.is_ascii_lowercase())
        {
            normalized.to_mut()[start + 1..start + 3].make_ascii_uppercase();
        }
    }
    normalized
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
            "toy%20%2a~%3f",
            "toy%20%2a~%3F",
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

    #[test]
    fn overlapping_matches_are_redacted_without_reprocessing_markers() {
        let scrubber = Scrubber::new(
            ["sensitive-data", "data-tail", "redacted"]
                .map(|value| Zeroizing::new(value.to_owned())),
        );
        assert_eq!(scrubber.redact("é sensitive-data-tail"), "é [redacted]");
        assert_eq!(
            scrubber.redact("É SENSITIVE-DATA-TAIL"),
            "É SENSITIVE-DATA-TAIL"
        );
        assert_eq!(format!("{scrubber:?}"), "Scrubber");
    }
}
