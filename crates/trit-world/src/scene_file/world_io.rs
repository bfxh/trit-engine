//! `World` and `WorldSet` text serialization impl blocks.

use super::*;

impl World {
    /// This world as deterministic scene text.
    ///
    /// Records are sorted (zone, id) so the same world always produces the same
    /// bytes; ids and `next_*` counters are written, not re-derived, so adding a
    /// body after a load cannot reuse a live id.
    pub fn to_scene_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{WORLD_HEADER_V20}");
        write_world_lines(self, &mut out);
        out
    }

    /// Read one world from scene text.
    pub fn from_scene_text(text: &str) -> Result<Self, SceneError> {
        let mut reader = Reader::new(text);
        let (line, header) = reader
            .next()
            .ok_or_else(|| parse_error(1, "empty scene file"))?;
        if header != WORLD_HEADER_V1
            && header != WORLD_HEADER_V2
            && header != WORLD_HEADER_V3
            && header != WORLD_HEADER_V4
            && header != WORLD_HEADER_V5
            && header != WORLD_HEADER_V6
            && header != WORLD_HEADER_V7
            && header != WORLD_HEADER_V8
            && header != WORLD_HEADER_V9
            && header != WORLD_HEADER_V10
            && header != WORLD_HEADER_V11
            && header != WORLD_HEADER_V12
            && header != WORLD_HEADER_V13
            && header != WORLD_HEADER_V14
            && header != WORLD_HEADER_V15
            && header != WORLD_HEADER_V16
            && header != WORLD_HEADER_V17
            && header != WORLD_HEADER_V18
            && header != WORLD_HEADER_V19
            && header != WORLD_HEADER_V20
        {
            return Err(parse_error(
                line,
                format!("expected `{WORLD_HEADER_V1}` to `{WORLD_HEADER_V20}`"),
            ));
        }
        let world = parse_world(&mut reader, line)?;
        if let Some((line, trailing)) = reader.next() {
            return Err(parse_error(
                line,
                format!("trailing line `{trailing}` after `end`"),
            ));
        }
        Ok(world)
    }

    /// Write this world to `path`.
    pub fn save_scene(&self, path: impl AsRef<Path>) -> io::Result<()> {
        std::fs::write(path, self.to_scene_text())
    }

    /// Read a world from `path`.
    pub fn load_scene(path: impl AsRef<Path>) -> Result<Self, SceneError> {
        let text = std::fs::read_to_string(path)?;
        Self::from_scene_text(&text)
    }
}

impl WorldSet {
    /// This set as deterministic scene text, one `scene` block per world.
    pub fn to_scenes_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{SET_HEADER}");
        let _ = writeln!(out, "ticks {}", self.ticks());
        for world in self.worlds() {
            let _ = writeln!(out, "scene");
            write_world_lines(world, &mut out);
        }
        let _ = writeln!(out, "end");
        out
    }

    /// Read a set from scene text.
    pub fn from_scenes_text(text: &str) -> Result<Self, SceneError> {
        let mut reader = Reader::new(text);
        let (line, header) = reader
            .next()
            .ok_or_else(|| parse_error(1, "empty scene set file"))?;
        if header != SET_HEADER {
            return Err(parse_error(line, format!("expected `{SET_HEADER}`")));
        }

        let (line, ticks_line) = reader
            .next()
            .ok_or_else(|| parse_error(line, "missing `ticks`"))?;
        let tokens = tokens(ticks_line);
        expect(&tokens, 2, line)?;
        if tokens[0] != "ticks" {
            return Err(parse_error(line, "expected `ticks`"));
        }
        let ticks = u64_at(&tokens, 1, line, "ticks")?;

        let mut set = Self::new();
        loop {
            let (line, record) = reader
                .next()
                .ok_or_else(|| parse_error(line, "missing final `end`"))?;
            match record {
                "scene" => {
                    let world = parse_world(&mut reader, line)?;
                    set.add(world);
                }
                "end" => break,
                other => {
                    return Err(parse_error(
                        line,
                        format!("expected `scene` or `end`, got `{other}`"),
                    ))
                }
            }
        }
        if let Some((line, trailing)) = reader.next() {
            return Err(parse_error(
                line,
                format!("trailing line `{trailing}` after `end`"),
            ));
        }
        set.ticks = ticks;
        Ok(set)
    }

    /// Write this set to `path`.
    pub fn save_scenes(&self, path: impl AsRef<Path>) -> io::Result<()> {
        std::fs::write(path, self.to_scenes_text())
    }

    /// Read a set from `path`.
    pub fn load_scenes(path: impl AsRef<Path>) -> Result<Self, SceneError> {
        let text = std::fs::read_to_string(path)?;
        Self::from_scenes_text(&text)
    }
}
