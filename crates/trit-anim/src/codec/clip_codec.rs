//! `AnimationClip` text serialization impl.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

impl AnimationClip {
    /// Serializes the clip deterministically as `trit-anim-clip 1` text.
    ///
    /// Tracks are written in canonical target order, markers in their stored
    /// `(time_ns, name)` order, and the result always ends with a newline.
    /// This method cannot fail; use [`AnimationClip::try_to_text`] to enforce
    /// [`MAX_CLIP_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(CLIP_HEADER);
        out.push('\n');
        out.push_str("name ");
        push_escaped_string(self.name(), &mut out);
        out.push('\n');
        let _ = writeln!(out, "duration_ns {}", self.duration_ns());
        for track in self.tracks() {
            encode_track(track, &mut out);
        }
        for marker in self.markers() {
            let _ = write!(out, "marker {} ", marker.time_ns);
            push_escaped_string(&marker.name, &mut out);
            out.push('\n');
        }
        out
    }

    /// Like [`AnimationClip::to_text`], but rejects output larger than
    /// [`MAX_CLIP_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, AnimError> {
        let text = self.to_text();
        if text.len() > MAX_CLIP_TEXT_BYTES {
            return Err(AnimError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_CLIP_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a clip from `trit-anim-clip 1` text strictly.
    ///
    /// Every rule of [`AnimationClip::new`] plus the canonical grammar is
    /// enforced; failures report a 1-based line number (or 0 for document-wide
    /// failures) and never return a partial clip.
    pub fn from_text(text: &str) -> Result<AnimationClip, AnimError> {
        let lines = document_lines(text)?;
        if lines.first().copied() != Some(CLIP_HEADER) {
            return Err(parse_error(1, format!("expected header {CLIP_HEADER:?}")));
        }
        if lines.len() < 2 {
            return Err(parse_error(2, "missing name line"));
        }
        let name_rest = lines[1]
            .strip_prefix("name ")
            .ok_or_else(|| parse_error(2, "expected `name \"...\"`"))?;
        let name = parse_quoted_full(name_rest, 2, MAX_NAME_BYTES, "clip name")?;
        check_name_text("clip name", &name, 2)?;

        if lines.len() < 3 {
            return Err(parse_error(3, "missing duration_ns line"));
        }
        let duration_rest = lines[2]
            .strip_prefix("duration_ns ")
            .ok_or_else(|| parse_error(3, "expected `duration_ns <u64>`"))?;
        let duration_ns = parse_canonical_u64(duration_rest, 3, "duration_ns")?;
        if duration_ns == 0 || duration_ns > MAX_DURATION_NS {
            return Err(parse_error(
                3,
                format!("duration {duration_ns} ns must be in 1..={MAX_DURATION_NS} ns"),
            ));
        }

        let mut tracks: Vec<Track> = Vec::new();
        let mut markers: Vec<Marker> = Vec::new();
        let mut previous_target: Option<TrackTarget> = None;
        let mut previous_marker: Option<(u64, String)> = None;
        let mut total_keyframes = 0usize;
        let mut index = 3usize;

        while index < lines.len() {
            let line_no = index + 1;
            let line = lines[index];
            if let Some(rest) = line.strip_prefix("track ") {
                if tracks.len() >= MAX_TRACKS {
                    return Err(parse_error(
                        line_no,
                        format!("track count exceeds the limit of {MAX_TRACKS}"),
                    ));
                }
                let mut parts = rest.split(' ');
                let entity_token = parts.next().unwrap_or("");
                let property_token = parts.next().unwrap_or("");
                if entity_token.is_empty() || property_token.is_empty() || parts.next().is_some() {
                    return Err(parse_error(
                        line_no,
                        "track line needs exactly `<entity> <property>`",
                    ));
                }
                let raw_entity = parse_canonical_u64(entity_token, line_no, "entity id")?;
                let entity = EntityId::new(raw_entity)
                    .ok_or_else(|| parse_error(line_no, "entity id must be non-zero"))?;
                let property = parse_property(property_token, line_no)?;
                let target = TrackTarget::new(entity, property);
                if let Some(previous) = &previous_target {
                    if target == *previous {
                        return Err(parse_error(line_no, format!("duplicate track {target}")));
                    }
                    if target < *previous {
                        return Err(parse_error(
                            line_no,
                            format!(
                                "track {target} is out of order; tracks must be written in ascending (entity, property) order"
                            ),
                        ));
                    }
                }
                previous_target = Some(target.clone());
                index += 1;

                let mut keyframes: Vec<Keyframe> = Vec::new();
                let mut first_kind: Option<std::mem::Discriminant<KeyframeValue>> = None;
                let mut previous_time: Option<u64> = None;
                let mut closed = false;
                while index < lines.len() {
                    let key_line_no = index + 1;
                    let key_line = lines[index];
                    if key_line == "end" {
                        index += 1;
                        closed = true;
                        break;
                    }
                    let Some(key_rest) = key_line.strip_prefix("key ") else {
                        return Err(parse_error(
                            key_line_no,
                            format!(
                                "expected `key <time_ns> <interpolation> <value>` or `end`, found {key_line:?}"
                            ),
                        ));
                    };
                    if keyframes.len() >= MAX_KEYFRAMES_PER_TRACK {
                        return Err(parse_error(
                            key_line_no,
                            format!("track has more than {MAX_KEYFRAMES_PER_TRACK} keyframes"),
                        ));
                    }
                    let Some((time_token, value_part)) = key_rest.split_once(' ') else {
                        return Err(parse_error(
                            key_line_no,
                            "key line needs a time, an interpolation and a value",
                        ));
                    };
                    let Some((interpolation_token, value_token)) = value_part.split_once(' ')
                    else {
                        return Err(parse_error(
                            key_line_no,
                            "key line needs an interpolation and a value",
                        ));
                    };
                    let time_ns = parse_canonical_u64(time_token, key_line_no, "keyframe time")?;
                    if time_ns > duration_ns {
                        return Err(parse_error(
                            key_line_no,
                            format!(
                                "keyframe time {time_ns} ns is beyond the clip duration {duration_ns} ns"
                            ),
                        ));
                    }
                    if let Some(previous) = previous_time {
                        if time_ns <= previous {
                            return Err(parse_error(
                                key_line_no,
                                format!(
                                    "keyframe time {time_ns} ns is not strictly after the previous key time {previous} ns"
                                ),
                            ));
                        }
                    }
                    previous_time = Some(time_ns);
                    let interpolation =
                        Interpolation::from_token(interpolation_token).ok_or_else(|| {
                            parse_error(
                                key_line_no,
                                format!("unknown interpolation {interpolation_token:?}"),
                            )
                        })?;
                    if value_token.is_empty() {
                        return Err(parse_error(key_line_no, "missing keyframe value"));
                    }
                    let value = parse_keyframe_value(value_token, key_line_no)?;
                    check_keyframe_value(&target.property, &value)
                        .map_err(|reason| parse_error(key_line_no, reason))?;
                    let kind = std::mem::discriminant(&value);
                    match first_kind {
                        None => first_kind = Some(kind),
                        Some(expected) if expected != kind => {
                            return Err(parse_error(
                                key_line_no,
                                format!(
                                    "keyframe value type {} differs from the track's first keyframe",
                                    value.kind()
                                ),
                            ));
                        }
                        Some(_) => {}
                    }
                    total_keyframes += 1;
                    if total_keyframes > MAX_TOTAL_KEYFRAMES {
                        return Err(parse_error(
                            key_line_no,
                            format!(
                                "total keyframe count exceeds the limit of {MAX_TOTAL_KEYFRAMES}"
                            ),
                        ));
                    }
                    keyframes.push(Keyframe::new(time_ns, value, interpolation));
                    index += 1;
                }
                if !closed {
                    return Err(parse_error(
                        line_no,
                        "unterminated track block (missing end)",
                    ));
                }
                if keyframes.is_empty() {
                    return Err(parse_error(
                        line_no,
                        format!("track {target} has no keyframes"),
                    ));
                }
                tracks.push(Track::new(target, keyframes));
            } else if let Some(rest) = line.strip_prefix("marker ") {
                if markers.len() >= MAX_MARKERS {
                    return Err(parse_error(
                        line_no,
                        format!("marker count exceeds the limit of {MAX_MARKERS}"),
                    ));
                }
                let Some((time_token, name_text)) = rest.split_once(' ') else {
                    return Err(parse_error(
                        line_no,
                        "marker line needs `<time_ns> \"<name>\"`",
                    ));
                };
                let time_ns = parse_canonical_u64(time_token, line_no, "marker time")?;
                if time_ns > duration_ns {
                    return Err(parse_error(
                        line_no,
                        format!(
                            "marker time {time_ns} ns is beyond the clip duration {duration_ns} ns"
                        ),
                    ));
                }
                let marker_name =
                    parse_quoted_full(name_text, line_no, MAX_NAME_BYTES, "marker name")?;
                check_name_text("marker name", &marker_name, line_no)?;
                if let Some((previous_time, previous_name)) = &previous_marker {
                    if (time_ns, marker_name.as_str()) <= (*previous_time, previous_name.as_str()) {
                        return Err(parse_error(
                            line_no,
                            "markers must be written in strictly increasing (time_ns, name) order",
                        ));
                    }
                }
                previous_marker = Some((time_ns, marker_name.clone()));
                markers.push(Marker::new(time_ns, marker_name));
                index += 1;
            } else {
                return Err(parse_error(line_no, format!("unknown field {line:?}")));
            }
        }

        AnimationClip::new(name, duration_ns, tracks, markers)
            .map_err(|error| parse_error(0, error.to_string()))
    }

    /// Atomically writes the clip as `trit-anim-clip 1` text to `path`.
    ///
    /// The text is checked against [`MAX_CLIP_TEXT_BYTES`], written to a unique
    /// temporary file in the destination directory, synced, and renamed over
    /// `path`. On any failure the temporary file is removed and `path` keeps its
    /// previous contents.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), AnimError> {
        let path = path.as_ref();
        let text = self.try_to_text()?;
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let mut last_error: Option<AnimError> = None;
        for _ in 0..32 {
            let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let mut temp_name = OsString::from(".");
            temp_name.push(
                path.file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("clip")),
            );
            temp_name.push(format!(".tmp-{}-{counter}", std::process::id()));
            let temp_path = parent.join(temp_name);
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(io_error("create temporary file for", &temp_path, &error))
                }
            };
            let written = file
                .write_all(text.as_bytes())
                .and_then(|()| file.sync_all());
            drop(file);
            if let Err(error) = written {
                let _ = fs::remove_file(&temp_path);
                return Err(io_error("write temporary file", &temp_path, &error));
            }
            if let Err(error) = fs::rename(&temp_path, path) {
                let _ = fs::remove_file(&temp_path);
                last_error = Some(io_error("replace", path, &error));
                break;
            }
            return Ok(());
        }
        Err(last_error.unwrap_or_else(|| {
            AnimError::Io(format!(
                "could not create a unique temporary file next to {}",
                path.display()
            ))
        }))
    }

    /// Loads a clip from a `trit-anim-clip 1` file written by
    /// [`AnimationClip::save`] (or any valid clip text).
    ///
    /// Files larger than [`MAX_CLIP_TEXT_BYTES`] are rejected before reading
    /// their full contents.
    pub fn load(path: impl AsRef<Path>) -> Result<AnimationClip, AnimError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(|error| io_error("read", path, &error))?;
        if metadata.len() > MAX_CLIP_TEXT_BYTES as u64 {
            return Err(AnimError::TextTooLarge {
                bytes: usize::try_from(metadata.len()).unwrap_or(usize::MAX),
                limit: MAX_CLIP_TEXT_BYTES,
            });
        }
        let bytes = fs::read(path).map_err(|error| io_error("read", path, &error))?;
        if bytes.len() > MAX_CLIP_TEXT_BYTES {
            return Err(AnimError::TextTooLarge {
                bytes: bytes.len(),
                limit: MAX_CLIP_TEXT_BYTES,
            });
        }
        let text = String::from_utf8(bytes).map_err(|_| AnimError::Parse {
            line: 0,
            message: "clip text is not valid UTF-8".to_owned(),
        })?;
        AnimationClip::from_text(&text)
    }
}
