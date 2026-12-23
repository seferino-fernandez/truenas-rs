//! Secret-string wrapper backed by [`secrecy`] that redacts values in `Debug`
//! output and zeroes memory on drop, plus single-secret scrubbing for errors.

use std::{collections::HashMap, fmt, sync::Arc};

pub use secrecy::{ExposeSecret, SecretString};

/// The single masked value that stands in for every secret in scrubbed output.
pub(crate) const MASKED_VALUE: &str = "********";

/// Precomputed single-secret scrubber shared cheaply between client settings
/// and the active connection.
#[derive(Clone)]
pub(crate) struct SecretScrubber(Arc<PreparedSecret>);

enum ScrubTarget {
    Inactive,
    Active {
        /// The secret as it appears inside a JSON string, when different from raw.
        escaped: Option<String>,
    },
}

struct PreparedSecret {
    secret: SecretString,
    target: ScrubTarget,
}

impl fmt::Debug for SecretScrubber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretScrubber({MASKED_VALUE})")
    }
}

impl SecretScrubber {
    /// Prepares `secret` once for scrubbing text and JSON.
    ///
    /// An empty or whitespace-only secret would mask every gap between words,
    /// so it is never scrubbed. A very short secret, such as one character, is
    /// still scrubbed wherever it appears, which can mangle unrelated output.
    pub(crate) fn new(secret: SecretString) -> Self {
        let raw = secret.expose_secret();
        let target = if raw.trim().is_empty() {
            ScrubTarget::Inactive
        } else {
            let escaped = json_escaped(raw).filter(|escaped| escaped != raw);
            ScrubTarget::Active { escaped }
        };
        Self(Arc::new(PreparedSecret { secret, target }))
    }

    /// Returns the underlying secret for login. Use sparingly and never log the result.
    pub(crate) fn expose_secret(&self) -> &str {
        self.0.secret.expose_secret()
    }

    /// Scrubs the raw, JSON-escaped, and form-encoded forms of this secret from
    /// `message`, returning `None` when the text is unchanged.
    pub(crate) fn scrub_changed(&self, message: &str) -> Option<String> {
        let ScrubTarget::Active { escaped } = &self.0.target else {
            return None;
        };
        replace_in(message, self.0.secret.expose_secret(), escaped.as_deref())
    }

    /// Scrubs the raw, JSON-escaped, and form-encoded forms of this secret from
    /// `message`.
    ///
    /// Only the matching bytes are replaced, preserving surrounding error details.
    pub(crate) fn scrub_text(&self, message: &str) -> String {
        self.scrub_changed(message)
            .unwrap_or_else(|| message.to_owned())
    }

    /// Scrubs this secret from every string and object key in `value`.
    /// Keys that collide once scrubbed are all kept, as [`rename_keys`] describes.
    pub(crate) fn scrub_json(&self, value: &mut serde_json::Value) {
        if !matches!(self.0.target, ScrubTarget::Active { .. }) {
            return;
        }
        self.scrub_json_inner(value);
    }

    fn scrub_json_inner(&self, value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(string) => {
                if let Some(scrubbed) = self.scrub_changed(string) {
                    *string = scrubbed;
                }
            }
            serde_json::Value::Array(elements) => {
                for element in elements {
                    self.scrub_json_inner(element);
                }
            }
            serde_json::Value::Object(object) => {
                for member in object.values_mut() {
                    self.scrub_json_inner(member);
                }
                rename_keys(object, |key| self.scrub_changed(key));
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            }
        }
    }
}

#[cfg(test)]
impl From<&str> for SecretScrubber {
    fn from(value: &str) -> Self {
        Self::new(SecretString::from(value))
    }
}

/// Escapes `raw` as the content of a JSON string.
fn json_escaped(raw: &str) -> Option<String> {
    let serialized = serde_json::to_string(raw).ok()?;
    serialized
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .map(str::to_string)
}

// Keep the original spelling of everything outside a matched key, including
// unrelated percent escapes. Form encoding permits mixed literal and escaped bytes.
fn replace_in(message: &str, raw: &str, escaped: Option<&str>) -> Option<String> {
    let encoded = message.contains(['%', '+']);
    let mut replaced = String::new();
    let mut remaining = message;
    let mut unmatched = message;
    while !remaining.is_empty() {
        let raw_match = remaining.starts_with(raw).then_some(raw.len());
        let escaped_match = escaped.filter(|s| remaining.starts_with(s)).map(str::len);
        let form_match = if encoded {
            form_prefix_len(remaining.as_bytes(), raw.as_bytes())
        } else {
            None
        };
        if let Some(len) = raw_match.max(escaped_match).max(form_match) {
            replaced.push_str(unmatched.get(..unmatched.len().checked_sub(remaining.len())?)?);
            replaced.push_str(MASKED_VALUE);
            remaining = remaining.get(len..)?;
            unmatched = remaining;
        } else {
            remaining = remaining.get(remaining.chars().next()?.len_utf8()..)?;
        }
    }
    if replaced.is_empty() {
        return None;
    }
    replaced.push_str(unmatched);
    Some(replaced)
}

fn form_prefix_len(mut input: &[u8], key: &[u8]) -> Option<usize> {
    let original = input.len();
    for expected in key {
        let (byte, rest) = match input {
            [b'%', hi, lo, rest @ ..] if hi.is_ascii_hexdigit() && lo.is_ascii_hexdigit() => {
                let digits = [*hi, *lo];
                let hex = std::str::from_utf8(&digits).ok()?;
                (u8::from_str_radix(hex, 16).ok()?, rest)
            }
            [b'+', rest @ ..] => (b' ', rest),
            [byte, rest @ ..] => (*byte, rest),
            [] => return None,
        };
        if byte != *expected {
            return None;
        }
        input = rest;
    }
    original.checked_sub(input.len())
}

/// Renames every key of `object` that `rename` changes, keeping every entry.
///
/// Keys that `rename` leaves alone keep their names. A renamed key that
/// collides with one of them, or with an earlier renamed key, gets the
/// first free suffix of ` (2)`, ` (3)` and so on, so two keys that mask to the same
/// text both survive, as `https://u:********@h` and
/// `https://u:********@h (2)`. Renamed keys are visited in the map's order,
/// so the result is deterministic. A map with no key to rename is not
/// rebuilt.
fn rename_keys(
    object: &mut serde_json::Map<String, serde_json::Value>,
    rename: impl Fn(&str) -> Option<String>,
) {
    if !object.keys().any(|key| rename(key).is_some()) {
        return;
    }
    let mut renamed = Vec::new();
    for (key, value) in std::mem::take(object) {
        match rename(&key) {
            Some(new_key) => renamed.push((new_key, value)),
            None => {
                let _kept = object.insert(key, value);
            }
        }
    }
    let mut next_suffix: HashMap<String, usize> = HashMap::new();
    for (key, value) in renamed {
        let mut candidate = key.clone();
        if object.contains_key(&candidate) {
            let suffix = next_suffix.entry(key.clone()).or_insert(2);
            loop {
                candidate = format!("{key} ({suffix})");
                *suffix = suffix.saturating_add(1);
                if !object.contains_key(&candidate) {
                    break;
                }
            }
        }
        let _kept = object.insert(candidate, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_is_redacted() {
        let secret = SecretString::from("super-secret-value");
        let rendered = format!("{secret:?}");
        assert!(!rendered.contains("super-secret-value"));
        assert!(
            rendered.contains("REDACTED"),
            "unexpected debug: {rendered}"
        );
    }

    #[test]
    fn expose_secret_returns_inner() {
        let secret = SecretString::from("abc123".to_string());
        assert_eq!(secret.expose_secret(), "abc123");
    }

    #[test]
    fn deserializes_from_bare_string() {
        let secret: SecretString = serde_json::from_str("\"my-token\"").unwrap();
        assert_eq!(secret.expose_secret(), "my-token");
    }

    #[test]
    fn scrubber_debug_is_redacted_and_exposes_secret() {
        let scrubber = SecretScrubber::from("super-secret-value");
        assert_eq!(scrubber.expose_secret(), "super-secret-value");
        let rendered = format!("{scrubber:?}");
        assert!(!rendered.contains("super-secret-value"));
        assert_eq!(rendered, "SecretScrubber(********)");
    }

    #[test]
    fn raw_escaped_and_encoded_forms_are_scrubbed() {
        let scrubber = SecretScrubber::from("hunter2\"&tail");
        assert_eq!(
            scrubber.scrub_text("key hunter2\"&tail rejected"),
            "key ******** rejected"
        );
        assert_eq!(
            scrubber.scrub_text(r#"{"k":"hunter2\"&tail"}"#),
            r#"{"k":"********"}"#
        );
        assert_eq!(scrubber.scrub_text("q=hunter2%22%26tail"), "q=********");
        assert_eq!(scrubber.scrub_changed("unrelated text"), None);
    }

    #[test]
    fn scrubbing_masks_a_secret_holding_a_delimiter_whole() {
        for secret in ["hunter2&strandedtail", "hunter2 strandedtail"] {
            let text = format!("rejected password={secret}");
            assert_eq!(
                SecretScrubber::from(secret).scrub_text(&text),
                "rejected password=********"
            );
        }
    }

    #[test]
    fn scrubbing_masks_a_secret_in_unkeyed_text() {
        let mut value = serde_json::json!({"note":"the key is k3y"});
        SecretScrubber::from("k3y").scrub_json(&mut value);
        assert_eq!(value["note"], "the key is ********");
    }

    #[test]
    fn scrubbing_masks_a_map_keyed_by_the_secret() {
        let mut value = serde_json::json!({"secret":1,"https://u:pw@h":2});
        SecretScrubber::from("secret").scrub_json(&mut value);
        assert_eq!(value, serde_json::json!({"********":1,"https://u:pw@h":2}));
    }

    #[test]
    fn unrelated_encoded_text_is_preserved() {
        let scrubber = SecretScrubber::from("different secret");
        let input = "safe%20text+and+symbols%2Fremain";

        assert_eq!(scrubber.scrub_text(input), input);
    }

    #[test]
    fn literal_percent_with_non_hex_digits_is_scrubbed_when_part_of_secret() {
        for (secret, encoded) in [("a %zz", "a+%zz"), ("a %0z", "a+%0z"), ("a %z0", "a+%z0")] {
            let scrubber = SecretScrubber::from(secret);
            assert_eq!(
                scrubber.scrub_text(&format!("q={encoded}&end")),
                "q=********&end",
                "{secret}"
            );
        }
    }

    #[test]
    fn an_empty_or_whitespace_secret_scrubs_nothing() {
        for secret in ["", " ", "\t\n "] {
            let scrubber = SecretScrubber::from(secret);
            assert_eq!(scrubber.scrub_text("some text\there"), "some text\there");
            let mut value = serde_json::json!({"a b": "some text"});
            scrubber.scrub_json(&mut value);
            assert_eq!(value, serde_json::json!({"a b": "some text"}));
        }
    }

    #[test]
    fn object_keys_are_scrubbed() {
        let scrubber = SecretScrubber::from("k3y");
        let mut value = serde_json::json!({"k3y": 1, "x-k3y-y": {"k3y": "k3y"}});
        scrubber.scrub_json(&mut value);
        assert_eq!(
            value,
            serde_json::json!({"********": 1, "x-********-y": {"********": "********"}})
        );
    }

    #[test]
    fn json_strings_are_scrubbed_at_any_depth() {
        let scrubber = SecretScrubber::from("k3y");
        let mut value = serde_json::json!({"a": ["see k3y", {"b": "k3y"}], "c": 1});
        scrubber.scrub_json(&mut value);
        assert_eq!(
            value,
            serde_json::json!({"a": ["see ********", {"b": "********"}], "c": 1})
        );
    }

    #[test]
    fn a_renamed_key_never_replaces_a_kept_one() {
        let mut object = serde_json::Map::new();
        object.extend([
            ("a".to_string(), serde_json::json!(1)),
            ("b".to_string(), serde_json::json!(2)),
            ("b (2)".to_string(), serde_json::json!(3)),
        ]);

        rename_keys(&mut object, |key| (key == "a").then(|| "b".to_string()));

        assert_eq!(
            serde_json::Value::Object(object),
            serde_json::json!({ "b": 2, "b (2)": 3, "b (3)": 1 })
        );
    }
}
