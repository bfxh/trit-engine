//! Encoded-length helper, primitive writers and `Reader`.
//!
//! Split out of `external.rs` in round 107; same code, own module.

use super::*;

pub(super) fn request_encoded_len(
    request: &ExternalImportRequest,
) -> Result<usize, ExternalImporterError> {
    let too_large =
        |what: &'static str, length: usize, limit: usize| ExternalImporterError::TooLarge {
            what,
            length: length as u64,
            limit,
        };
    if request.importer.len() > usize::from(u16::MAX) {
        return Err(too_large(
            "importer name",
            request.importer.len(),
            usize::from(u16::MAX),
        ));
    }
    if request.path.len() > u32::MAX as usize {
        return Err(too_large("path", request.path.len(), u32::MAX as usize));
    }
    let mut total = REQUEST_FIXED_BYTES;
    total =
        total
            .checked_add(2 + request.importer.len())
            .ok_or(ExternalImporterError::TooLarge {
                what: "request",
                length: u64::MAX,
                limit: MAX_EXTERNAL_REQUEST_BYTES,
            })?;
    total = total
        .checked_add(4 + request.path.len())
        .ok_or(ExternalImporterError::TooLarge {
            what: "request",
            length: u64::MAX,
            limit: MAX_EXTERNAL_REQUEST_BYTES,
        })?;
    total = total
        .checked_add(4)
        .ok_or(ExternalImporterError::TooLarge {
            what: "request",
            length: u64::MAX,
            limit: MAX_EXTERNAL_REQUEST_BYTES,
        })?;
    for (key, value) in &request.settings {
        if key.len() > usize::from(u16::MAX) {
            return Err(too_large("settings key", key.len(), usize::from(u16::MAX)));
        }
        if value.len() > u32::MAX as usize {
            return Err(too_large("settings value", value.len(), u32::MAX as usize));
        }
        total = total.checked_add(2 + key.len() + 4 + value.len()).ok_or(
            ExternalImporterError::TooLarge {
                what: "request",
                length: u64::MAX,
                limit: MAX_EXTERNAL_REQUEST_BYTES,
            },
        )?;
    }
    total = total
        .checked_add(8 + request.source.len())
        .ok_or(ExternalImporterError::TooLarge {
            what: "request",
            length: u64::MAX,
            limit: MAX_EXTERNAL_REQUEST_BYTES,
        })?;
    Ok(total)
}

pub(super) fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Bounds-checked little-endian reader over a byte slice.
pub(super) struct Reader<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) position: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    pub(super) fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    pub(super) fn take(
        &mut self,
        len: usize,
        what: &'static str,
    ) -> Result<&'a [u8], ExternalImporterError> {
        let Some(end) = self.position.checked_add(len) else {
            return Err(ExternalImporterError::Truncated { what });
        };
        if end > self.bytes.len() {
            return Err(ExternalImporterError::Truncated { what });
        }
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or(ExternalImporterError::Truncated { what })?;
        self.position = end;
        Ok(slice)
    }

    pub(super) fn read_magic(&mut self) -> Result<(), ExternalImporterError> {
        let magic = self.take(EXTERNAL_IMPORTER_MAGIC.len(), "magic")?;
        if magic != EXTERNAL_IMPORTER_MAGIC.as_slice() {
            return Err(ExternalImporterError::BadMagic);
        }
        Ok(())
    }

    pub(super) fn read_u8(&mut self, what: &'static str) -> Result<u8, ExternalImporterError> {
        let slice = self.take(1, what)?;
        slice
            .first()
            .copied()
            .ok_or(ExternalImporterError::Truncated { what })
    }

    pub(super) fn read_u16(&mut self, what: &'static str) -> Result<u16, ExternalImporterError> {
        let slice = self.take(2, what)?;
        let mut array = [0u8; 2];
        array.copy_from_slice(slice);
        Ok(u16::from_le_bytes(array))
    }

    pub(super) fn read_u32(&mut self, what: &'static str) -> Result<u32, ExternalImporterError> {
        let slice = self.take(4, what)?;
        let mut array = [0u8; 4];
        array.copy_from_slice(slice);
        Ok(u32::from_le_bytes(array))
    }

    pub(super) fn read_u64(&mut self, what: &'static str) -> Result<u64, ExternalImporterError> {
        let slice = self.take(8, what)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(slice);
        Ok(u64::from_le_bytes(array))
    }

    pub(super) fn read_str(
        &mut self,
        len: usize,
        what: &'static str,
    ) -> Result<&'a str, ExternalImporterError> {
        let bytes = self.take(len, what)?;
        std::str::from_utf8(bytes).map_err(|_| ExternalImporterError::InvalidUtf8 { what })
    }

    pub(super) fn finish(&self) -> Result<(), ExternalImporterError> {
        let remaining = self.remaining();
        if remaining != 0 {
            return Err(ExternalImporterError::TrailingBytes { remaining });
        }
        Ok(())
    }
}
