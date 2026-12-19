//! Simplified BCP 47 locale identifiers with canonical casing.

use std::fmt;
use std::str::FromStr;

use crate::error::L10nError;

/// Longest accepted locale tag in bytes (matches the BCP 47 tag length cap).
pub const MAX_LOCALE_LEN: usize = 35;

/// Largest number of subtags (language included, e.g. `zh-Hans-CN` has three).
pub const MAX_LOCALE_SUBTAGS: usize = 4;

/// A canonicalized locale identifier such as `en`, `zh-CN` or `pt-BR`.
///
/// # Accepted syntax
///
/// Subtags are separated by `-` or `_` (`_` is normalized to `-`). There must
/// be 1..=[`MAX_LOCALE_SUBTAGS`] subtags and the whole tag is at most
/// [`MAX_LOCALE_LEN`] bytes:
///
/// - The first subtag (language) is 2 or 3 ASCII letters.
/// - Every following subtag is 2..=8 ASCII alphanumeric characters.
///
/// # Canonical casing
///
/// Parsing is case-insensitive and canonicalizes deterministically:
///
/// - Language subtags are lowercased (`en`, `pt`).
/// - Four-letter alphabetic subtags are title-cased (`Hans`, `Latn`).
/// - Two-letter alphabetic subtags and three-digit numeric subtags are
///   uppercased (`BR`, `CN`, `419`).
/// - All other subtags are lowercased.
///
/// Canonical tags compare equal as strings (`zh-cn` and `ZH_CN` both become
/// `zh-CN`), order lexicographically and hash consistently.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocaleId(String);

impl LocaleId {
    /// Parses and canonicalizes a locale tag.
    ///
    /// # Errors
    ///
    /// [`L10nError::InvalidLocale`] if the tag does not match the documented
    /// syntax.
    pub fn parse(text: &str) -> Result<Self, L10nError> {
        let invalid = || L10nError::InvalidLocale {
            locale: text.to_string(),
        };
        if text.is_empty() || text.len() > MAX_LOCALE_LEN || !text.is_ascii() {
            return Err(invalid());
        }
        let parts: Vec<&str> = text.split(['-', '_']).collect();
        if parts.is_empty() || parts.len() > MAX_LOCALE_SUBTAGS {
            return Err(invalid());
        }
        for (index, part) in parts.iter().enumerate() {
            if part.is_empty() {
                return Err(invalid());
            }
            if index == 0 {
                if !(2..=3).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_alphabetic())
                {
                    return Err(invalid());
                }
            } else if !(2..=8).contains(&part.len())
                || !part.bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return Err(invalid());
            }
        }
        let mut canonical = String::with_capacity(text.len());
        for (index, part) in parts.iter().enumerate() {
            if index != 0 {
                canonical.push('-');
            }
            if index == 0 {
                canonical.push_str(&part.to_ascii_lowercase());
            } else if part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
                let mut chars = part.chars();
                if let Some(first) = chars.next() {
                    canonical.push(first.to_ascii_uppercase());
                    canonical.push_str(&chars.as_str().to_ascii_lowercase());
                }
            } else if (part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
                || (part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit()))
            {
                canonical.push_str(&part.to_ascii_uppercase());
            } else {
                canonical.push_str(&part.to_ascii_lowercase());
            }
        }
        Ok(Self(canonical))
    }

    /// The canonical tag string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The language subtag (the part before the first `-`).
    pub fn language(&self) -> &str {
        self.0.split('-').next().unwrap_or(&self.0)
    }
}

impl fmt::Display for LocaleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for LocaleId {
    type Err = L10nError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}
