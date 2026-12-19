//! Strict line-oriented text parsing helpers shared by all text formats.

/// Maximum byte length of a single line in any text format produced here.
pub(crate) const MAX_TEXT_LINE_BYTES: usize = 2048;

/// A parse failure tied to a 1-based line number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LineError {
    pub(crate) line: usize,
    pub(crate) message: String,
}

impl LineError {
    pub(crate) fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

/// Splits strict LF-only text into lines.
///
/// The input must be non-empty UTF-8 text ending in exactly one final `\n`.
/// Carriage returns, empty lines, overlong lines and missing final newlines
/// are rejected. The returned slice excludes the terminating newline.
pub(crate) fn strict_lines(text: &str) -> Result<Vec<&str>, LineError> {
    if text.is_empty() {
        return Err(LineError::new(1, "empty text"));
    }
    if let Some(pos) = text.find('\r') {
        let line = text.as_bytes().get(..pos).map_or(1, |prefix| {
            prefix.iter().filter(|&&b| b == b'\n').count() + 1
        });
        return Err(LineError::new(
            line,
            "carriage return is not allowed; use LF line endings",
        ));
    }
    let Some(body) = text.strip_suffix('\n') else {
        let line = text.bytes().filter(|&b| b == b'\n').count() + 1;
        return Err(LineError::new(line, "missing trailing newline"));
    };
    let mut lines = Vec::new();
    for (index, line) in body.split('\n').enumerate() {
        let number = index + 1;
        if line.is_empty() {
            return Err(LineError::new(number, "empty line"));
        }
        if line.len() > MAX_TEXT_LINE_BYTES {
            return Err(LineError::new(
                number,
                format!("line exceeds {MAX_TEXT_LINE_BYTES} bytes"),
            ));
        }
        lines.push(line);
    }
    Ok(lines)
}

/// Splits a line on single ASCII spaces and requires exactly `N` non-extra
/// tokens. Empty tokens are preserved so field parsers reject stray spaces.
pub(crate) fn fixed_tokens<const N: usize>(line: &str) -> Option<[&str; N]> {
    let mut out = [""; N];
    let mut tokens = line.split(' ');
    for slot in &mut out {
        *slot = tokens.next()?;
    }
    if tokens.next().is_some() {
        return None;
    }
    Some(out)
}

/// Parses a canonical unsigned 32-bit decimal integer: ASCII digits only, no
/// plus sign, no leading zeros except for `0` itself.
pub(crate) fn parse_u32_canonical(text: &str) -> Option<u32> {
    if !is_canonical_decimal(text) {
        return None;
    }
    text.parse::<u32>().ok()
}

/// Parses a canonical unsigned 64-bit decimal integer: ASCII digits only, no
/// plus sign, no leading zeros except for `0` itself.
pub(crate) fn parse_u64_canonical(text: &str) -> Option<u64> {
    if !is_canonical_decimal(text) {
        return None;
    }
    text.parse::<u64>().ok()
}

fn is_canonical_decimal(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    bytes.len() == 1 || bytes.first() != Some(&b'0')
}
