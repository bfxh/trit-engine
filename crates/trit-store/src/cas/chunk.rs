//! `CasSnapshotStore`: chunk ensure / verify, snapshot put and manifest writing.
//!
//! Split out of `cas.rs` in round 107; same code, own module.

use super::*;

impl CasSnapshotStore {
    pub(super) fn ensure_chunk(&self, bytes: &[u8], hash: ContentHash) -> Result<(), StoreError> {
        let path = self.chunk_path(hash);
        if path.exists() {
            return self.verify_chunk(&path, hash, bytes.len());
        }
        let parent = path.parent().expect("chunk path has parent");
        fs::create_dir_all(parent).map_err(|source| StoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temp = parent.join(format!(
            ".{}.{}.{}.tmp",
            hash.to_hex(),
            std::process::id(),
            stamp
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|source| StoreError::Io {
                path: temp.clone(),
                source,
            })?;
        if let Err(source) = file.write_all(bytes).and_then(|()| file.sync_data()) {
            let _ = fs::remove_file(&temp);
            return Err(StoreError::Io { path: temp, source });
        }
        drop(file);

        match fs::rename(&temp, &path) {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&temp);
                self.verify_chunk(&path, hash, bytes.len())
            }
            Err(source) => {
                let _ = fs::remove_file(&temp);
                Err(StoreError::Io { path, source })
            }
        }
    }

    pub(super) fn verify_chunk(
        &self,
        path: &Path,
        hash: ContentHash,
        expected_len: usize,
    ) -> Result<(), StoreError> {
        let metadata = fs::metadata(path).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if metadata.len() != expected_len as u64 {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "chunk length mismatch",
            });
        }
        let bytes = fs::read(path).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if ContentHash::of(&bytes) != hash {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "chunk content hash mismatch",
            });
        }
        Ok(())
    }

    pub fn put_with_meta(
        &mut self,
        zone: ZoneId,
        bytes: Vec<u8>,
        meta: SnapshotMeta,
    ) -> Result<SnapshotId, StoreError> {
        meta.validate()?;
        if bytes.len() as u64 > self.max_bytes {
            return Err(StoreError::SnapshotTooLarge {
                len: bytes.len() as u64,
                max: self.max_bytes,
            });
        }

        let mut chunks = Vec::new();
        for chunk in bytes.chunks(self.chunk_bytes) {
            let hash = ContentHash::of(chunk);
            self.ensure_chunk(chunk, hash)?;
            chunks.push(ChunkRef {
                hash,
                len: chunk.len() as u32,
            });
        }
        let total_len = bytes.len() as u64;
        let chunk_count = u32::try_from(chunks.len())
            .map_err(|_| StoreError::InvalidManifest("too many snapshot chunks"))?;
        let segment_count = u32::try_from(meta.segments.len())
            .map_err(|_| StoreError::InvalidManifest("too many journal segments"))?;
        let body = self.manifest_body(&chunks, &meta.segments);
        if body.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(StoreError::InvalidManifest(
                "snapshot manifest is too large",
            ));
        }
        let mut id = self.next_id()?;

        loop {
            let zone_root = self.zone_root(zone);
            fs::create_dir_all(&zone_root).map_err(|source| StoreError::Io {
                path: zone_root.clone(),
                source,
            })?;
            let final_path = self.candidate_path(zone, id);
            if final_path.exists() {
                id = self.next_id()?;
                continue;
            }
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let temp = zone_root.join(format!(
                ".{:020}.{}.{}.tmp",
                id.get(),
                std::process::id(),
                stamp
            ));
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(|source| StoreError::Io {
                    path: temp.clone(),
                    source,
                })?;
            let header = manifest_header(
                zone,
                id,
                total_len,
                chunk_count as usize,
                segment_count as usize,
                self.chunk_bytes,
                meta.durable_lsn,
                &body,
            );
            let result = file
                .write_all(&header)
                .and_then(|()| file.write_all(&body))
                .and_then(|()| file.sync_data());
            if let Err(source) = result {
                let _ = fs::remove_file(&temp);
                return Err(StoreError::Io { path: temp, source });
            }
            drop(file);

            if final_path.exists() {
                let _ = fs::remove_file(&temp);
                id = self.next_id()?;
                continue;
            }
            match fs::rename(&temp, &final_path) {
                Ok(()) => return Ok(id),
                Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
                    let _ = fs::remove_file(&temp);
                    id = self.next_id()?;
                }
                Err(source) => {
                    let _ = fs::remove_file(&temp);
                    return Err(StoreError::Io {
                        path: final_path,
                        source,
                    });
                }
            }
        }
    }

    pub(super) fn manifest_body(&self, chunks: &[ChunkRef], segments: &[SegmentSpan]) -> Vec<u8> {
        let mut body = Vec::with_capacity(
            chunks
                .len()
                .saturating_mul(CHUNK_ENTRY_LEN)
                .saturating_add(segments.len().saturating_mul(SEGMENT_ENTRY_V2_LEN)),
        );
        for chunk in chunks {
            body.extend_from_slice(chunk.hash.as_bytes());
            body.extend_from_slice(&chunk.len.to_le_bytes());
        }
        for span in segments {
            body.extend_from_slice(&span.first_lsn.get().to_le_bytes());
            body.extend_from_slice(&span.last_lsn.get().to_le_bytes());
            body.extend_from_slice(&span.file_len.to_le_bytes());
            body.extend_from_slice(&span.prefix_crc32.to_le_bytes());
        }
        body
    }

    pub(super) fn read_manifest_path(&self, path: &Path) -> Result<Manifest, StoreError> {
        let data = fs::read(path).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if data.len() < MANIFEST_HEADER_LEN {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "truncated snapshot manifest",
            });
        }
        let header = &data[..MANIFEST_HEADER_LEN];
        let body = &data[MANIFEST_HEADER_LEN..];
        if header[0..4] != MANIFEST_MAGIC {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "bad snapshot manifest magic",
            });
        }
        if header[4] != MANIFEST_VERSION_V1 && header[4] != MANIFEST_VERSION_V2 {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "unsupported snapshot manifest version",
            });
        }
        let segment_entry_len = if header[4] == MANIFEST_VERSION_V1 {
            SEGMENT_ENTRY_V1_LEN
        } else {
            SEGMENT_ENTRY_V2_LEN
        };
        if header[5..8] != [0, 0, 0]
            || header[44..48] != [0, 0, 0, 0]
            || header[60..64] != [0, 0, 0, 0]
        {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "non-zero reserved bytes in snapshot manifest",
            });
        }

        let zone = zone_from_path(path).ok_or_else(|| StoreError::InvalidSnapshot {
            path: path.to_path_buf(),
            reason: "snapshot manifest path is not inside a zone directory",
        })?;
        let stored_zone = u64::from_le_bytes(header[8..16].try_into().expect("8 bytes"));
        let stored_id = u64::from_le_bytes(header[16..24].try_into().expect("8 bytes"));
        let path_id = id_from_path(path).ok_or_else(|| StoreError::InvalidSnapshot {
            path: path.to_path_buf(),
            reason: "snapshot manifest filename is not a snapshot id",
        })?;
        let total_len = u64::from_le_bytes(header[24..32].try_into().expect("8 bytes"));
        let chunk_count = u32::from_le_bytes(header[32..36].try_into().expect("4 bytes")) as usize;
        let segment_count =
            u32::from_le_bytes(header[36..40].try_into().expect("4 bytes")) as usize;
        let chunk_bytes = u32::from_le_bytes(header[40..44].try_into().expect("4 bytes"));
        let durable = u64::from_le_bytes(header[48..56].try_into().expect("8 bytes"));
        if stored_zone != zone.get() {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest zone does not match its path",
            });
        }
        if stored_id != path_id.get() {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest id does not match its path",
            });
        }
        if total_len > self.max_bytes {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest length exceeds configured limit",
            });
        }
        if chunk_bytes == 0 {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest chunk size is zero",
            });
        }

        let expected_body = chunk_count
            .checked_mul(CHUNK_ENTRY_LEN)
            .and_then(|len| len.checked_add(segment_count.checked_mul(segment_entry_len)?))
            .ok_or(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest body overflows",
            })?;
        if body.len() != expected_body || body.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest body length is invalid",
            });
        }
        let expected_crc = crc32_parts(&[&header[..56], body]);
        let actual_crc = u32::from_le_bytes(header[56..60].try_into().expect("4 bytes"));
        if expected_crc != actual_crc {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest CRC mismatch",
            });
        }

        let (chunk_slices, _) =
            body[..chunk_count * CHUNK_ENTRY_LEN].as_chunks::<CHUNK_ENTRY_LEN>();
        let mut chunks = Vec::with_capacity(chunk_count);
        let mut measured = 0_u64;
        for entry in chunk_slices {
            let hash = ContentHash::from_bytes(entry[0..32].try_into().expect("32 bytes"));
            let len = u32::from_le_bytes(entry[32..36].try_into().expect("4 bytes"));
            measured = measured
                .checked_add(u64::from(len))
                .ok_or(StoreError::InvalidSnapshot {
                    path: path.to_path_buf(),
                    reason: "snapshot chunk lengths overflow",
                })?;
            if len as usize > chunk_bytes as usize {
                return Err(StoreError::InvalidSnapshot {
                    path: path.to_path_buf(),
                    reason: "snapshot chunk exceeds declared chunk size",
                });
            }
            chunks.push(ChunkRef { hash, len });
        }
        if measured != total_len {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot chunk lengths do not sum to total length",
            });
        }

        let segment_start = chunk_count * CHUNK_ENTRY_LEN;
        let mut segments = Vec::with_capacity(segment_count);
        for index in 0..segment_count {
            let start = segment_start + index * segment_entry_len;
            let entry = &body[start..start + segment_entry_len];
            let first_lsn = u64::from_le_bytes(entry[0..8].try_into().expect("8 bytes"));
            let last_lsn = u64::from_le_bytes(entry[8..16].try_into().expect("8 bytes"));
            let file_len = u64::from_le_bytes(entry[16..24].try_into().expect("8 bytes"));
            let prefix_crc32 = if segment_entry_len == SEGMENT_ENTRY_V2_LEN {
                u32::from_le_bytes(entry[24..28].try_into().expect("4 bytes"))
            } else {
                0
            };
            segments.push(SegmentSpan {
                first_lsn: Lsn::new(first_lsn),
                last_lsn: Lsn::new(last_lsn),
                file_len,
                prefix_crc32,
                prefix_crc_valid: segment_entry_len == SEGMENT_ENTRY_V2_LEN,
            });
        }
        let meta = SnapshotMeta::new(Lsn::new(durable), segments);
        meta.validate().map_err(|_| StoreError::InvalidSnapshot {
            path: path.to_path_buf(),
            reason: "snapshot manifest metadata is invalid",
        })?;

        Ok(Manifest {
            meta,
            chunks,
            total_len,
        })
    }
}
