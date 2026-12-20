//! Clean-room `.pkg` (`PKGV0001` / `PKGV0002`) archive reader and safe extractor
//! implemented strictly from `docs/formats/pkg.md`.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error::{PkgError, Result};
use crate::reader::BinReader;

const MAX_MAGIC_LEN: usize = 32;
const MAX_PATH_LEN: usize = 4096;
const MAX_ENTRY_COUNT: u32 = 250_000;

/// Parsed `.pkg` archive format version number (from `"PKGV####"`, e.g. `PKGV0001`, `PKGV0007`, `PKGV0020`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PkgVersion(pub u32);

impl PkgVersion {
    /// Parses a `"PKGV####"` magic string (4 ASCII digits) into a [`PkgVersion`].
    #[must_use]
    pub fn parse_magic(magic: &str) -> Option<Self> {
        let digits = magic.strip_prefix("PKGV")?;
        if digits.len() == 4 && digits.bytes().all(|b| b.is_ascii_digit()) {
            let num = digits.parse::<u32>().ok()?;
            if num >= 1 {
                return Some(Self(num));
            }
        }
        None
    }
}

/// Metadata for a single file packed inside a `.pkg` archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkgEntry {
    /// Original path string stored in the archive.
    pub raw_path: String,
    /// Normalized forward-slash path used for virtual lookup.
    pub normalized_path: String,
    /// Offset relative to the start of the payload section.
    pub relative_offset: u32,
    /// Absolute byte offset in the `.pkg` buffer.
    pub absolute_offset: usize,
    /// Payload size in bytes.
    pub length: usize,
}

/// Parsed Wallpaper Engine `.pkg` archive backed by an owned byte buffer for zero-copy slicing.
#[derive(Debug)]
pub struct PkgArchive {
    version: PkgVersion,
    magic: String,
    data_base_offset: usize,
    entries: Vec<PkgEntry>,
    index: HashMap<String, usize>,
    bytes: Vec<u8>,
}

impl PkgArchive {
    /// Loads and parses a `.pkg` file from disk.
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).map_err(|source| PkgError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_bytes(bytes)
    }

    /// Parses a `.pkg` archive from an in-memory byte vector.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        let total_len = bytes.len();
        let mut reader = BinReader::new(&bytes);

        let magic = reader.read_len_prefixed_string(MAX_MAGIC_LEN, "pkg_magic")?;
        let version = PkgVersion::parse_magic(&magic)
            .ok_or_else(|| PkgError::UnsupportedPkgVersion(magic.clone()))?;

        let entry_count = reader.read_u32("pkg_entry_count")?;
        if entry_count > MAX_ENTRY_COUNT {
            return Err(PkgError::OutOfBounds {
                context: format!("pkg entry_count {entry_count} exceeds cap {MAX_ENTRY_COUNT}"),
            });
        }

        let mut raw_entries = Vec::with_capacity(entry_count as usize);
        for _ in 0..entry_count {
            let raw_path = reader.read_len_prefixed_string(MAX_PATH_LEN, "pkg_entry_path")?;
            let relative_offset = reader.read_u32("pkg_entry_offset")?;
            let length = reader.read_u32("pkg_entry_length")? as usize;
            raw_entries.push((raw_path, relative_offset, length));
        }

        let data_base_offset = reader.position();
        let mut entries = Vec::with_capacity(raw_entries.len());
        let mut index = HashMap::with_capacity(raw_entries.len());

        for (raw_path, relative_offset, length) in raw_entries {
            let abs_start = data_base_offset
                .checked_add(relative_offset as usize)
                .ok_or_else(|| PkgError::OutOfBounds {
                    context: format!("offset overflow for `{raw_path}`"),
                })?;
            let abs_end = abs_start
                .checked_add(length)
                .ok_or_else(|| PkgError::OutOfBounds {
                    context: format!("end offset overflow for `{raw_path}`"),
                })?;
            if abs_end > total_len {
                return Err(PkgError::OutOfBounds {
                    context: format!(
                        "entry `{raw_path}` range {abs_start}..{abs_end} exceeds archive size {total_len}"
                    ),
                });
            }

            let normalized_path = normalize_virtual_path(&raw_path);
            let idx = entries.len();
            index.insert(normalized_path.clone(), idx);
            entries.push(PkgEntry {
                raw_path,
                normalized_path,
                relative_offset,
                absolute_offset: abs_start,
                length,
            });
        }

        Ok(Self {
            version,
            magic,
            data_base_offset,
            entries,
            index,
            bytes,
        })
    }

    /// Returns the parsed `.pkg` version enum.
    #[must_use]
    pub const fn version(&self) -> PkgVersion {
        self.version
    }

    /// Returns the raw magic string (e.g. `"PKGV0002"`).
    #[must_use]
    pub fn magic(&self) -> &str {
        &self.magic
    }

    /// Returns the byte offset where the payload data section begins.
    #[must_use]
    pub const fn data_base_offset(&self) -> usize {
        self.data_base_offset
    }

    /// Returns all entries in archive order.
    #[must_use]
    pub fn entries(&self) -> &[PkgEntry] {
        &self.entries
    }

    /// Looks up an entry's zero-copy payload bytes by virtual path (slashes normalized).
    #[must_use]
    pub fn get_bytes(&self, virtual_path: &str) -> Option<&[u8]> {
        let key = normalize_virtual_path(virtual_path);
        let &idx = self.index.get(&key)?;
        Some(self.entry_bytes(&self.entries[idx]))
    }

    /// Returns the zero-copy byte slice for a given [`PkgEntry`].
    #[must_use]
    pub fn entry_bytes(&self, entry: &PkgEntry) -> &[u8] {
        &self.bytes[entry.absolute_offset..entry.absolute_offset + entry.length]
    }

    /// Safely extracts every entry in this archive under `dest_dir`, rejecting any path
    /// attempting directory traversal (`..`, drive letters, or rooted paths).
    pub fn extract_all(&self, dest_dir: &Path) -> Result<Vec<PathBuf>> {
        fs::create_dir_all(dest_dir).map_err(|source| PkgError::Io {
            path: dest_dir.to_path_buf(),
            source,
        })?;

        let mut written = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            let safe_rel = validate_safe_relative_path(&entry.normalized_path)?;
            let out_path = dest_dir.join(safe_rel);
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|source| PkgError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            fs::write(&out_path, self.entry_bytes(entry)).map_err(|source| PkgError::Io {
                path: out_path.clone(),
                source,
            })?;
            written.push(out_path);
        }
        Ok(written)
    }
}

/// Normalizes backslashes to forward slashes and strips leading `./` or `/`.
#[must_use]
pub fn normalize_virtual_path(raw: &str) -> String {
    raw.replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn validate_safe_relative_path(normalized: &str) -> Result<PathBuf> {
    if normalized.is_empty() {
        return Err(PkgError::UnsafeEntryPath(normalized.to_string()));
    }
    // `Component::Prefix` only exists on Windows, so reject drive-letter paths (`C:/x`, `c:x`)
    // explicitly to keep extraction safe on every OS.
    let mut chars = normalized.chars();
    if let (Some(first), Some(':')) = (chars.next(), chars.next())
        && first.is_ascii_alphabetic()
    {
        return Err(PkgError::UnsafeEntryPath(normalized.to_string()));
    }
    let rel = Path::new(normalized);
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PkgError::UnsafeEntryPath(normalized.to_string()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(PkgError::UnsafeEntryPath(normalized.to_string()));
    }
    Ok(clean)
}

/// Helper to build a valid synthetic `.pkg` binary buffer (used in unit/integration tests).
#[must_use]
pub fn build_synthetic_pkg(magic: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(magic.len() as u32).to_le_bytes());
    out.extend_from_slice(magic.as_bytes());
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());

    let mut next_offset: u32 = 0;
    for (path, payload) in files {
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        out.extend_from_slice(&next_offset.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        next_offset += payload.len() as u32;
    }
    for (_, payload) in files {
        out.extend_from_slice(payload);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_synthetic_pkgv0002_archive() {
        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", br#"{"objects":[]}"#),
                (r"materials\bg.tex", b"TEXV0005\0dummy"),
            ],
        );

        let archive = PkgArchive::from_bytes(pkg_bytes).expect("valid synthetic pkg");
        assert_eq!(archive.version(), PkgVersion(2));
        assert_eq!(archive.entries().len(), 2);
        assert_eq!(
            archive.get_bytes("scene.json"),
            Some(br#"{"objects":[]}"#.as_slice())
        );
        assert_eq!(
            archive.get_bytes("materials/bg.tex"),
            Some(b"TEXV0005\0dummy".as_slice())
        );
    }

    #[test]
    fn rejects_unsupported_pkg_version_and_path_traversal() {
        let bad_ver = build_synthetic_pkg("NOTAPKG!", &[]);
        assert!(matches!(
            PkgArchive::from_bytes(bad_ver),
            Err(PkgError::UnsupportedPkgVersion(_))
        ));
        let zero_ver = build_synthetic_pkg("PKGV0000", &[]);
        assert!(matches!(
            PkgArchive::from_bytes(zero_ver),
            Err(PkgError::UnsupportedPkgVersion(_))
        ));

        assert!(validate_safe_relative_path("../escape.txt").is_err());
        assert!(validate_safe_relative_path("C:/windows/win.ini").is_err());
        assert!(validate_safe_relative_path("c:relative.txt").is_err());
    }
}
