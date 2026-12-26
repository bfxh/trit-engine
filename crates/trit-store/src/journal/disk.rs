//! Replay-from-disk, snapshot metadata, CRC and read-only segment scanning.
//!
//! Split out of `journal.rs` in round 107; same code, own module.

use super::*;

pub(super) fn replay_from_disk(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
    after: Lsn,
) -> Result<Vec<Record>, StoreError> {
    let mut records = Vec::new();
    replay_from_disk_visited(root, zone, options, after, |replayed| {
        records.push(Record {
            zone: replayed.zone,
            lsn: replayed.lsn,
            payload: replayed.payload.to_vec(),
        });
        Ok(())
    })?;
    Ok(records)
}

/// The one replay loop. `visit` sees each record borrowed from a single buffer
/// that is reused across records and segments, so the loop itself allocates
/// nothing per record (the `Vec<Record>` path pays `.to_vec()` in its visitor).
pub(super) fn replay_from_disk_visited<F>(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
    after: Lsn,
    mut visit: F,
) -> Result<usize, StoreError>
where
    F: FnMut(Replayed<'_>) -> Result<(), StoreError>,
{
    let zone_root = zone_directory(root, zone);
    let segments = list_segments(&zone_root)?;
    let mut visited = 0_usize;
    let mut scratch: Vec<u8> = Vec::new();

    for first in segments {
        let path = segment_path(&zone_root, first);
        let file = File::open(&path).map_err(|e| io_error(&path, e))?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let header = read_segment_header_from_file(&mut reader, &path, zone)?;
        if header.first_lsn != first {
            return Err(StoreError::InvalidHeader {
                path,
                reason: "segment header first_lsn does not match filename",
            });
        }

        let mut previous = None;
        let mut offset = SEGMENT_HEADER_LEN;
        while let Some((lsn, len, _)) = read_next_record_into(
            &mut reader,
            &path,
            options.max_record_bytes,
            previous,
            &mut scratch,
        )? {
            offset = offset.saturating_add(RECORD_HEADER_LEN + u64::from(len));
            previous = Some(lsn);
            if lsn > after {
                visit(Replayed {
                    zone,
                    lsn,
                    payload: &scratch[..len as usize],
                })?;
                visited += 1;
            }
        }
        let file_len = reader
            .get_ref()
            .metadata()
            .map_err(|e| io_error(&path, e))?
            .len();
        if file_len > offset {
            return Err(StoreError::InvalidRecord {
                path,
                reason: "torn tail in sealed segment",
            });
        }
    }

    Ok(visited)
}

pub(super) fn latest_lsn_read_only(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
) -> Result<Lsn, StoreError> {
    let zone_root = zone_directory(root, zone);
    let segments = list_segments(&zone_root)?;
    for first in segments.iter().rev() {
        let path = segment_path(&zone_root, *first);
        let scan = scan_segment_read_only(&path, zone, options, *first)?;
        if let Some(last_lsn) = scan.last {
            return Ok(last_lsn);
        }
    }
    Ok(Lsn::ZERO)
}

pub(super) fn snapshot_meta_from_disk(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
    durable_lsn: Lsn,
) -> Result<SnapshotMeta, StoreError> {
    let manifest = snapshot_manifest_from_disk(root, zone, options)?;
    if durable_lsn > manifest.durable_lsn {
        return Err(StoreError::InvalidManifest(
            "durable_lsn is beyond the visible journal",
        ));
    }
    // Spans stay as scanned; only the durable point moves back.
    let meta = SnapshotMeta::new(durable_lsn, manifest.segments);
    meta.validate()?;
    Ok(meta)
}

/// Latest LSN plus the manifest that proves it, from one pass per segment.
pub(super) fn snapshot_manifest_from_disk(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
) -> Result<SnapshotMeta, StoreError> {
    let zone_root = zone_directory(root, zone);
    let segments = list_segments(&zone_root)?;
    let mut spans = Vec::new();
    let mut max_lsn = Lsn::ZERO;

    for first in segments {
        let path = segment_path(&zone_root, first);
        let scan = scan_segment_read_only(&path, zone, options, first)?;
        if let Some(last_lsn) = scan.last {
            spans.push(SegmentSpan {
                first_lsn: first,
                last_lsn,
                file_len: scan.file_len,
                // Hashed while the records were verified, not by a second read.
                prefix_crc32: scan.prefix_crc32,
                prefix_crc_valid: true,
            });
            max_lsn = last_lsn;
        }
    }

    let meta = SnapshotMeta::new(max_lsn, spans);
    meta.validate()?;
    Ok(meta)
}

/// CRC32 of the first `len` bytes of a segment, streamed.
///
/// The prefix can be a whole 64 MiB segment, so this hashes in fixed 1 MiB
/// chunks instead of materialising the prefix in memory.
pub(super) fn crc32_file_prefix(path: &Path, len: u64) -> Result<u32, StoreError> {
    let file = File::open(path).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut take = file.take(len);
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut hasher = Crc32::new();
    let mut read_total = 0_u64;
    loop {
        let read = take.read(&mut buffer).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        read_total += read as u64;
    }
    if read_total != len {
        return Err(StoreError::InvalidManifest(
            "segment prefix is shorter than the snapshot manifest",
        ));
    }
    Ok(hasher.finish())
}

/// What one pass over a segment produces: the tail LSN, the exact byte length,
/// and the CRC of those bytes. Callers that need a manifest used to read the
/// file twice for this (once to scan, once to hash); now it is one read.
#[derive(Clone, Copy, Debug)]
pub(super) struct SegmentScan {
    pub(super) last: Option<Lsn>,
    pub(super) file_len: u64,
    pub(super) prefix_crc32: u32,
}

pub(super) fn scan_segment_read_only(
    path: &Path,
    zone: ZoneId,
    options: JournalOptions,
    expected_first: Lsn,
) -> Result<SegmentScan, StoreError> {
    let file = File::open(path).map_err(|e| io_error(path, e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let header = read_segment_header_from_file(&mut reader, path, zone)?;
    if header.first_lsn != expected_first {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "segment header first_lsn does not match filename",
        });
    }

    // The header bytes are deterministic, so they can be re-derived instead of
    // kept: the file is written by `segment_header_bytes`.
    let mut crc = Crc32::new();
    crc.update(&segment_header_bytes(zone, expected_first));

    let mut offset = SEGMENT_HEADER_LEN;
    let mut previous = None;
    let mut last = None;
    let mut scratch: Vec<u8> = Vec::new();
    while let Some((lsn, len, checksum)) = read_next_record_into(
        &mut reader,
        path,
        options.max_record_bytes,
        previous,
        &mut scratch,
    )? {
        offset = offset.saturating_add(RECORD_HEADER_LEN + u64::from(len));
        previous = Some(lsn);
        last = Some(lsn);
        crc.update(&record_header_bytes(lsn, len, checksum));
        crc.update(&scratch[..len as usize]);
    }
    let file_len = reader
        .get_ref()
        .metadata()
        .map_err(|e| io_error(path, e))?
        .len();
    if file_len != offset {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "torn tail in sealed segment",
        });
    }
    Ok(SegmentScan {
        last,
        file_len,
        prefix_crc32: crc.finish(),
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SegmentHeader {
    pub(super) first_lsn: Lsn,
}
