#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Deterministic localization tables, placeholders, fallback locales and
//! catalog persistence.
//!
//! `trit-l10n` is a pure value library (no threads, no global state, no I/O
//! beyond explicit `save`/`load` calls):
//!
//! - [`LocaleId`]: canonicalized locale tags (`en`, `zh-CN`, `pt-BR`,
//!   `zh-Hans-CN`) using a simplified BCP 47 grammar with deterministic casing.
//! - [`LocalizationTable`]: message keys (`menu.file`, `item.count.one`) mapped
//!   to UTF-8 text with strict validation, `insert`, `merge` policies
//!   ([`MergePolicy`]), the deterministic `trit-l10n 1` text format
//!   (`to_text`, `try_to_text`, `from_text`) and atomic `save` / `load` /
//!   `load_into`.
//! - [`Catalog`]: several tables keyed by locale, per-locale fallback chains
//!   that always end at the default locale (`set_fallback` rejects cycles),
//!   [`Catalog::translate`] returning a [`Translation`] that records which
//!   locale actually supplied the text, `{name}` placeholders with `{{`/`}}`
//!   escapes and a configurable [`MissingArgPolicy`], plus
//!   [`Catalog::translate_plural`] with simplified [`PluralRule`]s
//!   (`item.count.one` / `item.count.other` and friends, not full CLDR).
//!
//! # Semantics
//!
//! - Missing keys fall back through the chain and finally return
//!   [`L10nError::MissingKey`] (or the key itself from
//!   [`Catalog::translate_or_key`]); [`Translation::used_fallback`] reports
//!   whether a fallback locale was used.
//! - Argument values are inserted verbatim and never rescanned, so a value
//!   containing `{other}` cannot expand another placeholder.
//! - Every limit violation and malformed document is an explicit error; strict
//!   parsers never return partial data.
//!
//! ```
//! use std::collections::BTreeMap;
//! use trit_l10n::{Catalog, LocaleId, LocalizationTable};
//!
//! let en = LocaleId::parse("en").unwrap();
//! let fr = LocaleId::parse("fr").unwrap();
//! let mut en_table = LocalizationTable::new();
//! en_table.insert("greeting", "Hello, {name}!").unwrap();
//! let mut fr_table = LocalizationTable::new();
//! fr_table.insert("greeting", "Bonjour, {name} !").unwrap();
//!
//! let mut catalog = Catalog::new(en.clone());
//! catalog.add_table(en.clone(), en_table);
//! catalog.add_table(fr.clone(), fr_table);
//!
//! let mut args = BTreeMap::new();
//! args.insert("name", "Ada");
//! let translation = catalog.translate(&fr, "greeting", &args).unwrap();
//! assert_eq!(translation.text, "Bonjour, Ada !");
//! assert!(!translation.used_fallback());
//! ```

mod catalog;
mod error;
mod locale;
mod table;

pub use catalog::{
    Args, Catalog, MissingArgPolicy, PluralCategory, PluralRule, Translation, MAX_ARG_NAME_LEN,
    MAX_ARG_VALUE_BYTES, MAX_FALLBACKS,
};
pub use error::{L10nError, L10nIoError};
pub use locale::{LocaleId, MAX_LOCALE_LEN, MAX_LOCALE_SUBTAGS};
pub use table::{
    LocalizationTable, MergePolicy, MergeReport, MAX_DOCUMENT_BYTES, MAX_ENTRIES, MAX_KEY_LEN,
    MAX_TEXT_BYTES, TABLE_HEADER,
};
