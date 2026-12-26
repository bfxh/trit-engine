//! Segment file helpers: paths, headers, record reading, recovery and cold-zone opening.
//!
//! Split out of `journal.rs` in round 107; same code, own module.

use super::*;

pub fn zone_directory(root: impl AsRef<Path>, zone: ZoneId) -> PathBuf {
    root.as_ref().join(format!("zone-{}", zone.get()))
}

pub(super) fn segment_path(zone_root: &Path, first: Lsn) -> PathBuf {
    zone_root.join(format!("{:020}.seg", first.get()))
}

pub(super) fn list_segments(zone_root: &Path) -> Result<Vec<Lsn>, StoreError> {
    let entries = fs::read_dir(zone_root).map_err(|e| io_error(zone_root, e))?;
    let mut segments = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| io_error(zone_root, e))?;
        let path = entry.path();
        if path.extension() != Some(OsStr::new("seg")) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(OsStr::to_str) else {
            continue;
        };
        if let Ok(value) = stem.parse::<u64>() {
            segments.push(Lsn::new(value));
        }
    }
    segments.sort_unstable();
    Ok(segments)
}

pub(super) fn create_segment(path: &Path, zone: ZoneId, first: Lsn) -> Result<File, StoreError> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    file.write_all(&segment_header_bytes(zone, first))
        .map_err(|e| io_error(path, e))?;
    file.sync_data().map_err(|e| io_error(path, e))?;
    Ok(file)
}

pub(super) fn read_segment_header(
    path: &Path,
    expected_zone: ZoneId,
) -> Result<SegmentHeader, StoreError> {
    let mut file = File::open(path).map_err(|e| io_error(path, e))?;
    read_segment_header_from_file(&mut file, path, expected_zone)
}

pub(super) fn read_segment_header_from_file<R: Read>(
    file: &mut R,
    path: &Path,
    expected_zone: ZoneId,
) -> Result<SegmentHeader, StoreError> {
    let mut header = [0_u8; SEGMENT_HEADER_LEN as usize];
    file.read_exact(&mut header).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            StoreError::InvalidHeader {
                path: path.to_path_buf(),
                reason: "truncated segment header",
            }
        } else {
            io_error(path, e)
        }
    })?;
    decode_segment_header(&header, path, expected_zone)
}

pub(super) fn decode_segment_header(
    header: &[u8; SEGMENT_HEADER_LEN as usize],
    path: &Path,
    expected_zone: ZoneId,
) -> Result<SegmentHeader, StoreError> {
    if header[0..4] != SEGMENT_MAGIC {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "bad segment magic",
        });
    }
    if header[4] != FORMAT_VERSION {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "unsupported segment version",
        });
    }
    if header[5..8] != [0, 0, 0] {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "non-zero reserved bytes",
        });
    }
    if header[24..28] != [0, 0, 0, 0] {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "non-zero reserved bytes in segment header tail",
        });
    }
    let zone = ZoneId::new(u64::from_le_bytes(
        header[8..16].try_into().expect("8 bytes"),
    ));
    if zone != expected_zone {
        return Err(StoreError::ZoneMismatch {
            expected: expected_zone,
            actual: zone,
        });
    }
    let first_lsn = Lsn::new(u64::from_le_bytes(
        header[16..24].try_into().expect("8 bytes"),
    ));
    let checksum = u32::from_le_bytes(header[28..32].try_into().expect("4 bytes"));
    if crc32(&header[..28]) != checksum {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "segment header CRC mismatch",
        });
    }
    Ok(SegmentHeader { first_lsn })
}

pub(super) fn recover_last_segment(
    path: &Path,
    zone: ZoneId,
    options: JournalOptions,
    expected_first: Lsn,
) -> Result<(Option<Lsn>, u64), StoreError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let header = read_segment_header_from_file(&mut reader, path, zone)?;
    if header.first_lsn != expected_first {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "segment header first_lsn does not match filename",
        });
    }
    let mut offset = SEGMENT_HEADER_LEN;
    let mut previous = None;
    let mut last = None;

    let mut scratch: Vec<u8> = Vec::new();
    loop {
        match read_next_record_into(
            &mut reader,
            path,
            options.max_record_bytes,
            previous,
            &mut scratch,
        )? {
            Some((lsn, len, _)) => {
                offset = offset.saturating_add(RECORD_HEADER_LEN + u64::from(len));
                previous = Some(lsn);
                last = Some(lsn);
            }
            None => {
                let current_len = reader
                    .get_ref()
                    .metadata()
                    .map_err(|e| io_error(path, e))?
                    .len();
                if current_len > offset {
                    reader
                        .get_mut()
                        .set_len(offset)
                        .map_err(|e| io_error(path, e))?;
                    reader.get_mut().sync_all().map_err(|e| io_error(path, e))?;
                }
                return Ok((last, offset));
            }
        }
    }
}

/// Reads the next record into `payload`, verifying its header and CRC.
///
/// Returns `(lsn, len, checksum)` and leaves the bytes in `payload[..len]`;
/// `None` means a clean end of file (or a torn tail, which the caller checks
/// with file length). The checksum comes back so a one-pass caller can re-derive
/// the record header bytes for hashing without recomputing the CRC.
pub(super) fn read_next_record_into<R: Read>(
    file: &mut R,
    path: &Path,
    max_record_bytes: u64,
    previous: Option<Lsn>,
    payload: &mut Vec<u8>,
) -> Result<Option<(Lsn, u32, u32)>, StoreError> {
    let mut header = [0_u8; RECORD_HEADER_LEN as usize];
    if !read_exact_optional(file, &mut header, path)? {
        return Ok(None);
    }

    if header[0..4] != RECORD_MAGIC {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "bad record magic",
        });
    }
    if header[4] != FORMAT_VERSION {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "unsupported record version",
        });
    }
    if header[5] != 0 || header[6..8] != [0, 0] {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "non-zero record flags/reserved bytes",
        });
    }
    if header[20..24] != [0, 0, 0, 0] || header[28..32] != [0, 0, 0, 0] {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "non-zero record header reserved bytes",
        });
    }

    let lsn = Lsn::new(u64::from_le_bytes(
        header[8..16].try_into().expect("8 bytes"),
    ));
    if let Some(previous) = previous {
        if lsn <= previous {
            return Err(StoreError::NonMonotonicLsn {
                path: path.to_path_buf(),
                expected_after: previous,
                actual: lsn,
            });
        }
    }

    let len = u32::from_le_bytes(header[16..20].try_into().expect("4 bytes"));
    let len_u64 = u64::from(len);
    if len_u64 > max_record_bytes {
        return Err(StoreError::RecordTooLarge {
            path: path.to_path_buf(),
            len: len_u64,
            max: max_record_bytes,
        });
    }
    let expected_crc = u32::from_le_bytes(header[24..28].try_into().expect("4 bytes"));

    let payload_len = usize::try_from(len_u64).map_err(|_| StoreError::RecordTooLarge {
        path: path.to_path_buf(),
        len: len_u64,
        max: max_record_bytes,
    })?;
    payload.clear();
    payload.resize(payload_len, 0);
    if !read_exact_optional(file, payload, path)? {
        return Ok(None);
    }

    let actual_crc = record_crc(lsn.get(), len, payload);
    if actual_crc != expected_crc {
        return Err(StoreError::CrcMismatch {
            path: path.to_path_buf(),
            lsn,
        });
    }

    Ok(Some((lsn, len, expected_crc)))
}

pub(super) fn read_exact_optional<R: Read>(
    file: &mut R,
    buffer: &mut [u8],
    path: &Path,
) -> Result<bool, StoreError> {
    match file.read_exact(buffer) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(io_error(path, e)),
    }
}

pub(super) fn segment_header_bytes(zone: ZoneId, first: Lsn) -> [u8; SEGMENT_HEADER_LEN as usize] {
    let mut header = [0_u8; SEGMENT_HEADER_LEN as usize];
    header[0..4].copy_from_slice(&SEGMENT_MAGIC);
    header[4] = FORMAT_VERSION;
    header[8..16].copy_from_slice(&zone.get().to_le_bytes());
    header[16..24].copy_from_slice(&first.get().to_le_bytes());
    let checksum = crc32(&header[..28]);
    header[28..32].copy_from_slice(&checksum.to_le_bytes());
    header
}

pub(super) fn record_header_bytes(
    lsn: Lsn,
    len: u32,
    checksum: u32,
) -> [u8; RECORD_HEADER_LEN as usize] {
    let mut header = [0_u8; RECORD_HEADER_LEN as usize];
    header[0..4].copy_from_slice(&RECORD_MAGIC);
    header[4] = FORMAT_VERSION;
    header[8..16].copy_from_slice(&lsn.get().to_le_bytes());
    header[16..20].copy_from_slice(&len.to_le_bytes());
    header[24..28].copy_from_slice(&checksum.to_le_bytes());
    header
}

pub(super) fn make_sync_target(file: &File, path: &Path) -> Result<SyncTarget, StoreError> {
    Ok(SyncTarget {
        file: file.try_clone().map_err(|e| io_error(path, e))?,
        path: path.to_path_buf(),
    })
}

pub(super) fn new_sync_target(
    file: &File,
    path: &Path,
) -> Result<Arc<Mutex<SyncTarget>>, StoreError> {
    Ok(Arc::new(Mutex::new(make_sync_target(file, path)?)))
}

pub(super) fn io_error(path: &Path, source: io::Error) -> StoreError {
    StoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// One zone's cold-start result: its id plus the manifest proven from disk.
#[derive(Debug)]
pub struct ColdZone {
    pub zone: ZoneId,
    pub meta: SnapshotMeta,
}

/// How many workers [`cold_open_zones`] will actually use.
///
/// `requested == 0` means `min(zones, cores)`; anything else is still capped by
/// the zone count, because more workers than zones cannot shorten the wall time.
pub fn cold_open_threads(zones: usize, requested: usize) -> usize {
    let cap = if requested == 0 {
        thread::available_parallelism().map_or(1, |n| n.get())
    } else {
        requested
    };
    cap.min(zones.max(1)).max(1)
}

/// Prove every zone from disk in parallel: `open` + [`JournalReader::cold_manifest`].
///
/// This is the engine-side counterpart of what `zone_replay_bench` does for
/// replay: a shared work queue plus a fixed pool of
/// `cold_open_threads(zones, threads)` workers, instead of one thread per zone
/// (which thrashes once zones outnumber cores). Duplicate zone ids collapse,
/// results come back sorted by zone id, and on failure the lowest zone id wins,
/// so a broken zone reports the same error on every run regardless of timing.
pub fn cold_open_zones(
    root: impl AsRef<Path>,
    zones: &[ZoneId],
    options: JournalOptions,
    threads: usize,
) -> Result<Vec<ColdZone>, StoreError> {
    if zones.is_empty() {
        return Ok(Vec::new());
    }
    let root = root.as_ref();
    let mut order: Vec<ZoneId> = zones.to_vec();
    order.sort_unstable();
    order.dedup();

    let workers = cold_open_threads(order.len(), threads);
    let cursor = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<Result<ColdZone, StoreError>>>> =
        (0..order.len()).map(|_| Mutex::new(None)).collect();

    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = cursor.fetch_add(1, Ordering::Relaxed);
                if index >= order.len() {
                    break;
                }
                let zone = order[index];
                let outcome = JournalReader::open(root, zone, options)
                    .and_then(|reader| reader.cold_manifest())
                    .map(|meta| ColdZone { zone, meta });
                *slots[index].lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
            });
        }
    });

    let mut cold = Vec::with_capacity(order.len());
    for slot in slots {
        match slot.into_inner().unwrap_or_else(PoisonError::into_inner) {
            Some(Ok(zone)) => cold.push(zone),
            Some(Err(error)) => return Err(error),
            None => unreachable!("every zone slot is filled before the scope exits"),
        }
    }
    Ok(cold)
}
