//! Multi-locale catalog, fallback chains, placeholder formatting and plurals.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::L10nError;
use crate::locale::LocaleId;
use crate::table::{valid_key, LocalizationTable};

/// Longest allowed placeholder argument name in bytes.
pub const MAX_ARG_NAME_LEN: usize = 32;

/// Longest allowed placeholder argument value in UTF-8 bytes.
pub const MAX_ARG_VALUE_BYTES: usize = 1024;

/// Largest number of explicit fallback locales per locale.
pub const MAX_FALLBACKS: usize = 8;

/// Placeholder arguments: name -> value.
///
/// Names must match `[a-z_][a-z0-9_]*` and be 1..=32 bytes; values are at most
/// [`MAX_ARG_VALUE_BYTES`] bytes. Every argument supplied to `translate*` is
/// validated up front, whether or not the template references it.
pub type Args<'a> = BTreeMap<&'a str, &'a str>;

/// What to do when a template placeholder has no matching argument.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MissingArgPolicy {
    /// Return [`L10nError::MissingArg`] (the default).
    #[default]
    Error,
    /// Leave the placeholder text `{name}` in the output.
    Keep,
    /// Replace the placeholder with the empty string.
    Empty,
}

/// Grammatical number category used for plural message lookup.
///
/// The built-in [`PluralRule`]s only produce `Zero`, `One`, `Two` and `Other`;
/// `Few` and `Many` exist for API completeness and custom suffix handling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluralCategory {
    /// Zero items.
    Zero,
    /// Exactly one item.
    One,
    /// Exactly two items.
    Two,
    /// Few items (not produced by the built-in rules).
    Few,
    /// Many items (not produced by the built-in rules).
    Many,
    /// Everything else (the always-present fallback category).
    Other,
}

impl PluralCategory {
    /// Suffix appended to the base key: `"zero"`, `"one"`, `"two"`, `"few"`,
    /// `"many"` or `"other"`.
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }
}

/// Simplified plural rule (deliberately not full CLDR plural rules).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PluralRule {
    /// `count == 1` is [`PluralCategory::One`]; every other count is `Other`.
    #[default]
    OneOther,
    /// Every count is [`PluralCategory::Other`] (used by default for `zh`,
    /// `ja` and `ko`).
    OtherOnly,
    /// `0` -> `Zero`, `1` -> `One`, `2` -> `Two`, everything else -> `Other`.
    ZeroOneTwoOther,
}

impl PluralRule {
    /// The category this rule assigns to `count`.
    pub fn category(self, count: i64) -> PluralCategory {
        match self {
            Self::OneOther => {
                if count == 1 {
                    PluralCategory::One
                } else {
                    PluralCategory::Other
                }
            }
            Self::OtherOnly => PluralCategory::Other,
            Self::ZeroOneTwoOther => match count {
                0 => PluralCategory::Zero,
                1 => PluralCategory::One,
                2 => PluralCategory::Two,
                _ => PluralCategory::Other,
            },
        }
    }
}

/// The result of a successful lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Translation {
    /// The resolved key: the requested key for [`Catalog::translate`], or the
    /// suffix-qualified key (e.g. `item.count.one`) for
    /// [`Catalog::translate_plural`].
    pub key: String,
    /// The locale the caller asked for.
    pub requested_locale: LocaleId,
    /// The locale whose table actually supplied the message.
    pub locale_used: LocaleId,
    /// The formatted text.
    pub text: String,
}

impl Translation {
    /// Whether the message came from a fallback locale rather than the
    /// requested one.
    pub fn used_fallback(&self) -> bool {
        self.requested_locale != self.locale_used
    }
}

/// A multi-locale message catalog with per-locale tables and fallback chains.
///
/// Lookup for `(locale, key)` walks [`Catalog::fallback_chain`]: the requested
/// locale first, then its explicit fallback list (see [`Catalog::set_fallback`]),
/// then the default locale (deduplicated, order preserved). The first locale
/// whose table contains the key wins; if none does,
/// [`L10nError::MissingKey`] is returned. Formatting errors in the winning
/// template (`BadPlaceholder`, `MissingArg`) propagate and do not fall back.
#[derive(Clone, Debug)]
pub struct Catalog {
    default_locale: LocaleId,
    tables: BTreeMap<LocaleId, LocalizationTable>,
    fallbacks: BTreeMap<LocaleId, Vec<LocaleId>>,
    plural_rules: BTreeMap<LocaleId, PluralRule>,
    missing_arg_policy: MissingArgPolicy,
}

impl Catalog {
    /// Creates an empty catalog whose final fallback is `default_locale`.
    pub fn new(default_locale: LocaleId) -> Self {
        Self {
            default_locale,
            tables: BTreeMap::new(),
            fallbacks: BTreeMap::new(),
            plural_rules: BTreeMap::new(),
            missing_arg_policy: MissingArgPolicy::Error,
        }
    }

    /// The default locale used as the last entry of every fallback chain.
    pub fn default_locale(&self) -> &LocaleId {
        &self.default_locale
    }

    /// Adds (or replaces) the table for `locale`, returning the previous table.
    pub fn add_table(
        &mut self,
        locale: LocaleId,
        table: LocalizationTable,
    ) -> Option<LocalizationTable> {
        self.tables.insert(locale, table)
    }

    /// Removes the table for `locale`, returning it if it existed.
    pub fn remove_table(&mut self, locale: &LocaleId) -> Option<LocalizationTable> {
        self.tables.remove(locale)
    }

    /// The table registered for `locale`, if any.
    pub fn table(&self, locale: &LocaleId) -> Option<&LocalizationTable> {
        self.tables.get(locale)
    }

    /// Locales that have a table, sorted.
    pub fn locales(&self) -> Vec<&LocaleId> {
        self.tables.keys().collect()
    }

    /// Sets the ordered fallback list for `locale`.
    ///
    /// The stored list is used verbatim after the locale itself, and the
    /// default locale is always appended last (deduplicated), so
    /// [`Catalog::fallback_chain`] is `[locale, ...chain, default]`.
    ///
    /// A cycle is rejected: `locale` must not appear in the chain, and no
    /// chain entry may reach `locale` through its own stored fallback chain or
    /// the implicit fallback to the default locale. Chains are limited to
    /// [`MAX_FALLBACKS`] entries with no duplicates.
    ///
    /// # Errors
    ///
    /// - [`L10nError::FallbackCycle`] for direct or indirect cycles.
    /// - [`L10nError::FallbackLimit`] if `chain` is longer than [`MAX_FALLBACKS`].
    /// - [`L10nError::FallbackDuplicate`] if `chain` repeats a locale.
    pub fn set_fallback(&mut self, locale: LocaleId, chain: &[LocaleId]) -> Result<(), L10nError> {
        if chain.len() > MAX_FALLBACKS {
            return Err(L10nError::FallbackLimit {
                limit: MAX_FALLBACKS,
            });
        }
        let mut seen = BTreeSet::new();
        for entry in chain {
            if entry == &locale {
                return Err(L10nError::FallbackCycle {
                    locale: locale.to_string(),
                });
            }
            if !seen.insert(entry.clone()) {
                return Err(L10nError::FallbackDuplicate {
                    locale: entry.to_string(),
                });
            }
        }
        for entry in chain {
            if self.reaches(entry, &locale) {
                return Err(L10nError::FallbackCycle {
                    locale: locale.to_string(),
                });
            }
        }
        self.fallbacks.insert(locale, chain.to_vec());
        Ok(())
    }

    /// Removes the explicit fallback list for `locale`, returning whether one
    /// was stored. The implicit fallback to the default locale remains.
    pub fn clear_fallback(&mut self, locale: &LocaleId) -> bool {
        self.fallbacks.remove(locale).is_some()
    }

    /// The effective fallback chain for `locale`: `[locale, ...explicit, default]`
    /// with duplicates removed preserving first occurrence.
    pub fn fallback_chain(&self, locale: &LocaleId) -> Vec<LocaleId> {
        let mut chain = Vec::new();
        push_unique(&mut chain, locale);
        if let Some(explicit) = self.fallbacks.get(locale) {
            for entry in explicit {
                push_unique(&mut chain, entry);
            }
        }
        push_unique(&mut chain, &self.default_locale);
        chain
    }

    /// Sets the placeholder missing-argument policy (default
    /// [`MissingArgPolicy::Error`]).
    pub fn set_missing_arg_policy(&mut self, policy: MissingArgPolicy) {
        self.missing_arg_policy = policy;
    }

    /// The current placeholder missing-argument policy.
    pub fn missing_arg_policy(&self) -> MissingArgPolicy {
        self.missing_arg_policy
    }

    /// Overrides the plural rule used for `locale`.
    pub fn set_plural_rule(&mut self, locale: LocaleId, rule: PluralRule) {
        self.plural_rules.insert(locale, rule);
    }

    /// The plural rule in effect for `locale`: the stored override, otherwise
    /// [`PluralRule::OtherOnly`] for languages `zh`, `ja` and `ko`, otherwise
    /// [`PluralRule::OneOther`].
    pub fn plural_rule(&self, locale: &LocaleId) -> PluralRule {
        if let Some(rule) = self.plural_rules.get(locale) {
            return *rule;
        }
        match locale.language() {
            "zh" | "ja" | "ko" => PluralRule::OtherOnly,
            _ => PluralRule::OneOther,
        }
    }

    /// The plural category assigned to `count` for `locale`.
    pub fn plural_category(&self, locale: &LocaleId, count: i64) -> PluralCategory {
        self.plural_rule(locale).category(count)
    }

    /// Whether any locale in `locale`'s fallback chain defines `key`.
    pub fn has_key(&self, locale: &LocaleId, key: &str) -> bool {
        self.fallback_chain(locale).iter().any(|candidate| {
            self.tables
                .get(candidate)
                .is_some_and(|table| table.contains_key(key))
        })
    }

    /// Translates `key` for `locale` with `{name}` placeholder arguments.
    ///
    /// Steps:
    ///
    /// 1. `key` must satisfy the table key rule ([`L10nError::InvalidKey`]).
    /// 2. Every argument name and value is validated up front
    ///    ([`L10nError::InvalidArgName`], [`L10nError::ArgTooLong`]).
    /// 3. Locales in [`Catalog::fallback_chain`] are searched in order for the
    ///    first table containing `key`; if none does,
    ///    [`L10nError::MissingKey`] is returned.
    /// 4. The template is formatted: `{{` and `}}` are literal braces,
    ///    `{name}` is replaced by the argument value verbatim (values are never
    ///    rescanned, so placeholders inside values are not expanded). Any other
    ///    brace usage is [`L10nError::BadPlaceholder`]. A placeholder without an
    ///    argument follows [`MissingArgPolicy`].
    ///
    /// # Errors
    ///
    /// See above; [`L10nError`] carries the key and locale in its variants.
    pub fn translate(
        &self,
        locale: &LocaleId,
        key: &str,
        args: &Args<'_>,
    ) -> Result<Translation, L10nError> {
        if !valid_key(key) {
            return Err(L10nError::InvalidKey {
                key: key.to_string(),
            });
        }
        validate_args(args)?;
        for candidate in self.fallback_chain(locale) {
            let Some(table) = self.tables.get(&candidate) else {
                continue;
            };
            let Some(template) = table.get(key) else {
                continue;
            };
            let text = format_template(template, key, args, None, self.missing_arg_policy)?;
            return Ok(Translation {
                key: key.to_string(),
                requested_locale: locale.clone(),
                locale_used: candidate,
                text,
            });
        }
        Err(L10nError::MissingKey {
            key: key.to_string(),
            locale: locale.to_string(),
        })
    }

    /// Like [`Catalog::translate`], but returns `key` itself when translation
    /// fails for any reason (missing key, missing argument, bad placeholder).
    pub fn translate_or_key(&self, locale: &LocaleId, key: &str, args: &Args<'_>) -> String {
        match self.translate(locale, key, args) {
            Ok(translation) => translation.text,
            Err(_) => key.to_string(),
        }
    }

    /// Translates a plural message for `count`.
    ///
    /// The category is chosen by [`Catalog::plural_rule`] for the requested
    /// `locale`. Candidate keys are `{base_key}.{category}` and then
    /// `{base_key}.other` when the category is not `Other`; candidates are
    /// tried for each locale in the fallback chain in order, so a locale's own
    /// `.other` entry wins over the default locale's category-specific entry.
    ///
    /// `{count}` is available as a placeholder automatically (formatted as the
    /// decimal `count`) unless the caller supplies a `count` argument, which
    /// takes precedence. All other placeholders, quoting and missing-argument
    /// rules are identical to [`Catalog::translate`].
    ///
    /// # Errors
    ///
    /// As [`Catalog::translate`]; if no candidate exists anywhere,
    /// [`L10nError::MissingKey`] carries `{base_key}.other` as its key.
    pub fn translate_plural(
        &self,
        locale: &LocaleId,
        base_key: &str,
        count: i64,
        args: &Args<'_>,
    ) -> Result<Translation, L10nError> {
        if !valid_key(base_key) {
            return Err(L10nError::InvalidKey {
                key: base_key.to_string(),
            });
        }
        validate_args(args)?;
        let category = self.plural_category(locale, count);
        let mut suffixes = vec![category.suffix()];
        if category != PluralCategory::Other {
            suffixes.push(PluralCategory::Other.suffix());
        }
        let count_text = count.to_string();
        for candidate in self.fallback_chain(locale) {
            let Some(table) = self.tables.get(&candidate) else {
                continue;
            };
            for suffix in &suffixes {
                let resolved = format!("{base_key}.{suffix}");
                let Some(template) = table.get(&resolved) else {
                    continue;
                };
                let text = format_template(
                    template,
                    &resolved,
                    args,
                    Some(("count", count_text.as_str())),
                    self.missing_arg_policy,
                )?;
                return Ok(Translation {
                    key: resolved,
                    requested_locale: locale.clone(),
                    locale_used: candidate,
                    text,
                });
            }
        }
        Err(L10nError::MissingKey {
            key: format!("{base_key}.other"),
            locale: locale.to_string(),
        })
    }

    /// Whether `target` is reachable from `start` by following stored fallback
    /// lists and the implicit fallback to the default locale.
    fn reaches(&self, start: &LocaleId, target: &LocaleId) -> bool {
        let mut stack = vec![start.clone()];
        let mut seen: BTreeSet<LocaleId> = BTreeSet::new();
        while let Some(current) = stack.pop() {
            if &current == target {
                return true;
            }
            if !seen.insert(current.clone()) {
                continue;
            }
            if let Some(chain) = self.fallbacks.get(&current) {
                stack.extend(chain.iter().cloned());
            }
            if current != self.default_locale {
                stack.push(self.default_locale.clone());
            }
        }
        false
    }
}

fn push_unique(chain: &mut Vec<LocaleId>, locale: &LocaleId) {
    if !chain.contains(locale) {
        chain.push(locale.clone());
    }
}

/// Returns whether `name` matches `[a-z_][a-z0-9_]*` and is 1..=32 bytes.
pub(crate) fn valid_arg_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ARG_NAME_LEN
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
        && !name.as_bytes()[0].is_ascii_digit()
}

fn validate_args(args: &Args<'_>) -> Result<(), L10nError> {
    for (name, value) in args {
        if !valid_arg_name(name) {
            return Err(L10nError::InvalidArgName {
                name: (*name).to_string(),
            });
        }
        if value.len() > MAX_ARG_VALUE_BYTES {
            return Err(L10nError::ArgTooLong {
                name: (*name).to_string(),
                len: value.len(),
                max: MAX_ARG_VALUE_BYTES,
            });
        }
    }
    Ok(())
}

fn format_template(
    template: &str,
    key: &str,
    args: &Args<'_>,
    extra: Option<(&str, &str)>,
    policy: MissingArgPolicy,
) -> Result<String, L10nError> {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    out.push('{');
                    continue;
                }
                let mut name = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '}' {
                        closed = true;
                        break;
                    }
                    if c == '{' {
                        return Err(L10nError::BadPlaceholder {
                            key: key.to_string(),
                        });
                    }
                    name.push(c);
                }
                if !closed || !valid_arg_name(&name) {
                    return Err(L10nError::BadPlaceholder {
                        key: key.to_string(),
                    });
                }
                let value = args.get(name.as_str()).copied().or_else(|| {
                    extra.and_then(|(extra_name, extra_value)| {
                        (extra_name == name).then_some(extra_value)
                    })
                });
                match value {
                    Some(value) => out.push_str(value),
                    None => match policy {
                        MissingArgPolicy::Error => {
                            return Err(L10nError::MissingArg {
                                key: key.to_string(),
                                name,
                            });
                        }
                        MissingArgPolicy::Keep => {
                            out.push('{');
                            out.push_str(&name);
                            out.push('}');
                        }
                        MissingArgPolicy::Empty => {}
                    },
                }
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                    out.push('}');
                } else {
                    return Err(L10nError::BadPlaceholder {
                        key: key.to_string(),
                    });
                }
            }
            other => out.push(other),
        }
    }
    Ok(out)
}
