//! PNG image asset library scanning, loading and export.

use std::fs;
use std::path::{Path, PathBuf};

use crate::image::{MediaError, RgbaImage};

/// Directories under the asset root scanned for PNG images, in display order.
pub const LIBRARY_DIRS: [&str; 4] = ["textures", "icons", "images", "generated"];
/// Directory (under the asset root) that [`ImageLibrary::export_png`] writes to.
pub const GENERATED_DIR: &str = "generated";
/// Maximum number of PNG entries collected by one scan.
pub const MAX_LIBRARY_ENTRIES: usize = 256;

/// One image asset found in the library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryEntry {
    /// Stable id: forward-slash relative path from the asset root (for
    /// example `textures/floor.png` or `generated/floor_edit.png`).
    pub id: String,
    /// Display name: file stem (for example `floor`).
    pub name: String,
    /// Forward-slash relative path (same as `id`).
    pub relative_path: String,
    /// PNG width from the IHDR header.
    pub width: u32,
    /// PNG height from the IHDR header.
    pub height: u32,
    /// File size in bytes.
    pub bytes: u64,
    /// Folder tags derived from the path (for example `["textures"]`).
    pub tags: Vec<String>,
}

/// An asset-root-bound PNG library. Scanning only reads headers; pixels are
/// decoded on demand with [`ImageLibrary::load_image`].
#[derive(Clone, Debug)]
pub struct ImageLibrary {
    root: PathBuf,
    entries: Vec<LibraryEntry>,
}

impl ImageLibrary {
    /// Scans `root`'s library directories (`textures/`, `icons/`, `images/`,
    /// `generated/`) for PNG files and returns the sorted entry list.
    ///
    /// Missing directories are skipped; unreadable or non-PNG files are
    /// ignored so partially written files never break the library.
    pub fn scan(root: impl AsRef<Path>) -> Result<Self, MediaError> {
        let root = root.as_ref().to_path_buf();
        let entries = scan_entries(&root)?;
        Ok(Self { root, entries })
    }

    /// Asset root this library is bound to.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Current entries in display order.
    pub fn entries(&self) -> &[LibraryEntry] {
        &self.entries
    }

    /// Number of library entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the library has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up an entry by id.
    pub fn entry(&self, id: &str) -> Option<&LibraryEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// Rescans the asset root, replacing the entry list.
    pub fn reload(&mut self) -> Result<(), MediaError> {
        self.entries = scan_entries(&self.root)?;
        Ok(())
    }

    /// Decodes the image for `id` into RGBA8 pixels.
    pub fn load_image(&self, id: &str) -> Result<RgbaImage, MediaError> {
        let entry = self
            .entry(id)
            .ok_or_else(|| MediaError::AssetNotFound(id.to_owned()))?;
        let path = self.root.join(&entry.relative_path);
        RgbaImage::from_png_file(path)
    }

    /// Exports `image` to `<root>/generated/<sanitized name>_edit.png` (adding
    /// `_2`, `_3`, ... on collisions) and returns the new entry. Call
    /// [`ImageLibrary::reload`] afterwards so the entry list includes it.
    pub fn export_png(
        &self,
        name_hint: &str,
        image: &RgbaImage,
    ) -> Result<LibraryEntry, MediaError> {
        let stem = sanitize_stem(name_hint);
        let dir = self.root.join(GENERATED_DIR);
        fs::create_dir_all(&dir).map_err(|error| io_error(&dir, &error))?;
        let mut index = 1u32;
        let (file_stem, path) = loop {
            let candidate_stem = if index == 1 {
                format!("{stem}_edit")
            } else {
                format!("{stem}_edit_{index}")
            };
            let candidate = dir.join(format!("{candidate_stem}.png"));
            if !candidate.exists() {
                break (candidate_stem, candidate);
            }
            index += 1;
            if index > 999 {
                return Err(MediaError::InvalidName(format!(
                    "too many exports for '{stem}'"
                )));
            }
        };
        image.save_png(&path)?;
        let bytes = fs::metadata(&path)
            .map_err(|error| io_error(&path, &error))?
            .len();
        let relative_path = format!("{GENERATED_DIR}/{file_stem}.png");
        Ok(LibraryEntry {
            id: relative_path.clone(),
            name: file_stem,
            relative_path,
            width: image.width,
            height: image.height,
            bytes,
            tags: vec![GENERATED_DIR.to_owned()],
        })
    }
}

/// Sanitizes an export name hint into `[a-z0-9_-]` characters (ASCII
/// lowercase), collapsing other characters to `_`; empty becomes `"image"`.
pub fn sanitize_stem(name_hint: &str) -> String {
    let mut out = String::new();
    for ch in name_hint.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_owned();
    if trimmed.is_empty() {
        "image".to_owned()
    } else {
        trimmed.chars().take(48).collect()
    }
}

fn scan_entries(root: &Path) -> Result<Vec<LibraryEntry>, MediaError> {
    let mut entries = Vec::new();
    for folder in LIBRARY_DIRS {
        let dir = root.join(folder);
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_pngs(&dir, &mut files, 0)?;
        files.sort();
        for path in files {
            if entries.len() >= MAX_LIBRARY_ENTRIES {
                break;
            }
            if let Some(entry) = read_entry(root, &dir, &path, folder) {
                entries.push(entry);
            }
        }
    }
    Ok(entries)
}

fn collect_pngs(dir: &Path, out: &mut Vec<PathBuf>, depth: u8) -> Result<(), MediaError> {
    if depth > 2 {
        return Ok(());
    }
    let read_dir = match fs::read_dir(dir) {
        Ok(reader) => reader,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error(dir, &error)),
    };
    for entry in read_dir {
        let entry = entry.map_err(|error| io_error(dir, &error))?;
        let path = entry.path();
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if name.starts_with('.') || name.ends_with(".tmp") {
            continue;
        }
        let file_type = entry.file_type().map_err(|error| io_error(&path, &error))?;
        if file_type.is_dir() {
            collect_pngs(&path, out, depth + 1)?;
        } else if file_type.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn read_entry(_root: &Path, dir: &Path, path: &Path, folder: &str) -> Option<LibraryEntry> {
    let relative = path.strip_prefix(dir).ok()?;
    let relative_path = format!("{folder}/{}", relative.to_string_lossy().replace('\\', "/"));
    let bytes = fs::read(path).ok()?;
    let (width, height) = png_dimensions(&bytes)?;
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let mut tags = vec![folder.to_owned()];
    if let Some(parent) = relative.parent() {
        if !parent.as_os_str().is_empty() {
            tags.push(parent.to_string_lossy().replace('\\', "/"));
        }
    }
    Some(LibraryEntry {
        id: relative_path.clone(),
        name: stem,
        relative_path,
        width,
        height,
        bytes: bytes.len() as u64,
        tags,
    })
}

/// Reads PNG dimensions from the IHDR chunk without decoding pixels.
fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes.len() < 24 || bytes[..8] != SIGNATURE || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

fn io_error(path: &Path, error: &std::io::Error) -> MediaError {
    MediaError::Io(format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_root() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "trit-media-library-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("textures")).unwrap();
        path
    }

    #[test]
    fn scan_load_and_reload_roundtrip() {
        let root = temp_root();
        let a = RgbaImage::filled(4, 2, [255, 0, 0, 255]).unwrap();
        let b = RgbaImage::filled(3, 3, [0, 255, 0, 128]).unwrap();
        a.save_png(root.join("textures/a.png")).unwrap();
        b.save_png(root.join("textures/b.png")).unwrap();
        fs::write(root.join("textures/not_png.txt"), b"hello").unwrap();
        fs::write(root.join("textures/broken.png"), b"not a png").unwrap();

        let mut library = ImageLibrary::scan(&root).unwrap();
        let ids: Vec<&str> = library.entries().iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["textures/a.png", "textures/b.png"]);
        assert_eq!(library.entry("textures/a.png").unwrap().width, 4);
        assert_eq!(library.entry("textures/a.png").unwrap().height, 2);
        assert_eq!(
            library.entry("textures/a.png").unwrap().tags,
            vec!["textures"]
        );
        assert_eq!(library.load_image("textures/a.png").unwrap(), a);
        assert_eq!(library.load_image("textures/b.png").unwrap(), b);
        assert!(matches!(
            library.load_image("textures/missing.png"),
            Err(MediaError::AssetNotFound(_))
        ));

        // Export writes generated/ and reload lists it, avoiding collisions.
        let exported = library.export_png("My Photo!!", &b).unwrap();
        assert_eq!(exported.id, "generated/my_photo_edit.png");
        assert_eq!(exported.name, "my_photo_edit");
        assert_eq!(exported.tags, vec!["generated"]);
        let second = library.export_png("My Photo!!", &a).unwrap();
        assert_eq!(second.id, "generated/my_photo_edit_2.png");
        library.reload().unwrap();
        assert_eq!(library.len(), 4);
        assert_eq!(library.load_image(&exported.id).unwrap(), b);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn export_sanitizes_names_and_handles_empty_input() {
        assert_eq!(sanitize_stem("Hello World"), "hello_world");
        assert_eq!(sanitize_stem("a/b\\c:d"), "a_b_c_d");
        assert_eq!(sanitize_stem("!!!"), "image");
        assert_eq!(sanitize_stem(""), "image");
        let long = "A".repeat(100);
        assert!(sanitize_stem(&long).len() <= 48);

        let root = temp_root();
        let library = ImageLibrary::scan(&root).unwrap();
        let image = RgbaImage::filled(2, 2, [1, 2, 3, 255]).unwrap();
        let entry = library.export_png("", &image).unwrap();
        assert_eq!(entry.id, "generated/image_edit.png");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_root_is_an_empty_library() {
        let root = temp_root().join("does-not-exist");
        let library = ImageLibrary::scan(&root).unwrap();
        assert!(library.is_empty());
    }
}
