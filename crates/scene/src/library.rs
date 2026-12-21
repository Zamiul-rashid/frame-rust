//! Wallpaper library discovery across Steam Workshop (`431960`), the user's local
//! Wallpaper Engine default projects, and user-configured custom folders.
//!
//! Strictly reads metadata from the user's own disk at runtime; never bundles or copies assets.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::project::{WallpaperProject, WallpaperType};
use crate::steam::{WallpaperEnginePaths, auto_detect_wallpaper_engine_paths};

/// Origin category for a discovered wallpaper item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WallpaperSource {
    /// Subscribed Steam Workshop wallpaper (`steamapps/workshop/content/431960/<id>`).
    SteamWorkshop,
    /// Built-in Wallpaper Engine preset read from the user's own WE installation.
    WeDefaultProject,
    /// User-created local Wallpaper Engine project (`projects/myprojects`).
    WeMyProject,
    /// User-added custom local folder containing `project.json` wallpapers.
    CustomFolder,
}

impl WallpaperSource {
    /// Short human-readable label for CLI tables and UI badges.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SteamWorkshop => "Workshop",
            Self::WeDefaultProject => "WE Preset",
            Self::WeMyProject => "My Project",
            Self::CustomFolder => "Custom",
        }
    }
}

/// One discovered wallpaper folder ready for library browsing or launching.
#[derive(Debug, Clone)]
pub struct WallpaperLibraryEntry {
    /// Stable identifier (Steam Workshop numeric ID or folder name).
    pub id: String,
    /// Absolute directory containing `project.json`.
    pub dir: PathBuf,
    /// Display title (falls back to `id` if `project.json` title is blank).
    pub title: String,
    /// Parsed Wallpaper Engine content type.
    pub wallpaper_type: WallpaperType,
    /// Safely resolved entry file path (`scene.json`, `video.mp4`, `index.html`, `app.exe`, ...).
    pub entry_file: PathBuf,
    /// Optional verified preview thumbnail on disk (`preview.jpg` / `.png` / `.gif`).
    pub preview_path: Option<PathBuf>,
    /// Where this entry was discovered.
    pub source: WallpaperSource,
    /// Full deserialized `project.json` (including user-customizable properties).
    pub project: WallpaperProject,
}

impl WallpaperLibraryEntry {
    /// Returns a concise type label (`Scene`, `Video`, `Web`, `Application`, ...).
    #[must_use]
    pub fn type_label(&self) -> &str {
        match &self.wallpaper_type {
            WallpaperType::Scene => "Scene",
            WallpaperType::Video => "Video",
            WallpaperType::Web => "Web",
            WallpaperType::Application => "Application",
            WallpaperType::Preset => "Preset",
            WallpaperType::Live2D => "Live2D",
            WallpaperType::Other(raw) if !raw.is_empty() => raw.as_str(),
            WallpaperType::Other(_) => "Unknown",
        }
    }

    /// Loads one wallpaper directory containing `project.json` into a [`WallpaperLibraryEntry`].
    pub fn from_dir(dir: &Path, source: WallpaperSource) -> Result<Self, String> {
        let project = WallpaperProject::load_from_dir(dir).map_err(|e| e.to_string())?;
        let id = project
            .workshopid
            .as_ref()
            .and_then(|v| {
                v.as_str()
                    .map(ToString::to_string)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            })
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                dir.file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "wallpaper".to_string());

        let title = if project.title.trim().is_empty() {
            id.clone()
        } else {
            project.title.trim().to_string()
        };
        let wallpaper_type = project.wallpaper_type();
        let entry_file = project
            .resolve_entry_path(dir)
            .unwrap_or_else(|_| dir.join(&project.file));
        let preview_path = resolve_preview_path(dir, project.preview.as_deref());

        Ok(Self {
            id,
            dir: dir.to_path_buf(),
            title,
            wallpaper_type,
            entry_file,
            preview_path,
            source,
            project,
        })
    }
}

/// Aggregated result of scanning all configured wallpaper roots.
#[derive(Debug, Clone, Default)]
pub struct LibraryScanResult {
    /// Discovered wallpapers sorted deterministically by `(source, title, id)`.
    pub entries: Vec<WallpaperLibraryEntry>,
    /// Root directories that were inspected.
    pub scanned_roots: Vec<PathBuf>,
    /// Non-fatal per-folder parse errors (never silently swallowed).
    pub warnings: Vec<String>,
}

impl LibraryScanResult {
    /// Looks up an entry by Workshop ID, folder name, or case-insensitive exact/substring title.
    #[must_use]
    pub fn find_by_id_or_title(&self, query: &str) -> Option<&WallpaperLibraryEntry> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        if let Some(exact) = self
            .entries
            .iter()
            .find(|e| e.id.eq_ignore_ascii_case(q) || e.title.eq_ignore_ascii_case(q))
        {
            return Some(exact);
        }
        let q_low = q.to_ascii_lowercase();
        self.entries
            .iter()
            .find(|e| e.title.to_ascii_lowercase().contains(&q_low))
    }
}

/// Scans Steam Workshop (`431960`), the user's Wallpaper Engine default and local
/// projects (`projects/defaultprojects`, `projects/myprojects`), and any `extra_dirs`
/// for folders containing `project.json`.
#[must_use]
pub fn scan_wallpaper_library(
    extra_dirs: &[PathBuf],
    we_assets_override: Option<&Path>,
) -> LibraryScanResult {
    let mut result = LibraryScanResult::default();
    let mut seen_dirs: HashSet<String> = HashSet::new();

    let detected_we = we_assets_override
        .and_then(|assets| assets.parent())
        .and_then(|install| install.parent())
        .and_then(|common| common.parent())
        .and_then(|steamapps| steamapps.parent())
        .map(WallpaperEnginePaths::from_library_root)
        .filter(|p| p.install_dir.is_dir() || p.workshop_dir.is_dir())
        .or_else(auto_detect_wallpaper_engine_paths);

    if let Some(we_paths) = detected_we {
        if we_paths.workshop_dir.is_dir() {
            scan_root_dir(
                &we_paths.workshop_dir,
                WallpaperSource::SteamWorkshop,
                &mut seen_dirs,
                &mut result,
            );
        }
        scan_we_install_projects(&we_paths.install_dir, &mut seen_dirs, &mut result);
    }

    // If the user explicitly pointed `--we-assets` at a non-standard WE installation
    // (e.g. `D:\wallpaper_engine\assets`), also scan its sibling `projects/` subdirectories.
    if let Some(install_dir) = we_assets_override.and_then(|assets| assets.parent()) {
        scan_we_install_projects(install_dir, &mut seen_dirs, &mut result);
    }

    // Automatically scan frame-rust's built-in Free Catalog (`catalog`) and external downloads (`downloads`) roots.
    if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
        let app_root = PathBuf::from(local_appdata).join("frame-rust");
        for sub in ["catalog", "downloads"] {
            let dir = app_root.join(sub);
            if dir.is_dir() {
                scan_root_dir(
                    &dir,
                    WallpaperSource::CustomFolder,
                    &mut seen_dirs,
                    &mut result,
                );
            }
        }
    }

    for extra in extra_dirs {
        if extra.is_dir() {
            scan_root_dir(
                extra,
                WallpaperSource::CustomFolder,
                &mut seen_dirs,
                &mut result,
            );
        }
    }

    result.entries.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| {
                a.title
                    .to_ascii_lowercase()
                    .cmp(&b.title.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    result
}

fn scan_we_install_projects(
    install_dir: &Path,
    seen_dirs: &mut HashSet<String>,
    out: &mut LibraryScanResult,
) {
    let projects_dir = install_dir.join("projects");
    let default_projects = projects_dir.join("defaultprojects");
    if default_projects.is_dir() {
        scan_root_dir(
            &default_projects,
            WallpaperSource::WeDefaultProject,
            seen_dirs,
            out,
        );
    }
    let my_projects = projects_dir.join("myprojects");
    if my_projects.is_dir() {
        scan_root_dir(&my_projects, WallpaperSource::WeMyProject, seen_dirs, out);
    }
}

fn scan_root_dir(
    root: &Path,
    source: WallpaperSource,
    seen_dirs: &mut HashSet<String>,
    out: &mut LibraryScanResult,
) {
    out.scanned_roots.push(root.to_path_buf());

    // Support both a direct wallpaper directory (`root/project.json`) and a parent container
    // holding multiple wallpaper subdirectories (`root/<id>/project.json`).
    if root.join("project.json").is_file() {
        try_add_wallpaper_dir(root, source, seen_dirs, out);
        return;
    }

    let Ok(read_dir) = fs::read_dir(root) else {
        out.warnings
            .push(format!("cannot read directory `{}`", root.display()));
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("project.json").is_file() {
            try_add_wallpaper_dir(&path, source, seen_dirs, out);
        }
    }
}

fn try_add_wallpaper_dir(
    dir: &Path,
    source: WallpaperSource,
    seen_dirs: &mut HashSet<String>,
    out: &mut LibraryScanResult,
) {
    let key = dir
        .canonicalize()
        .unwrap_or_else(|_| dir.to_path_buf())
        .to_string_lossy()
        .to_ascii_lowercase();
    if !seen_dirs.insert(key) {
        return;
    }
    match WallpaperLibraryEntry::from_dir(dir, source) {
        Ok(entry) => out.entries.push(entry),
        Err(err) => out
            .warnings
            .push(format!("skipped `{}`: {err}", dir.display())),
    }
}

fn resolve_preview_path(dir: &Path, explicit_preview: Option<&str>) -> Option<PathBuf> {
    if let Some(rel) = explicit_preview {
        let trimmed = rel.trim();
        if !trimmed.is_empty() && !trimmed.contains("..") {
            let candidate = dir.join(trimmed);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for name in ["preview.jpg", "preview.png", "preview.gif", "preview.jpeg"] {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_custom_library_and_resolves_by_id_or_title() {
        let root = std::env::temp_dir().join("frame_rust_library_scan_test");
        let _ = fs::remove_dir_all(&root);
        let wp_a = root.join("100001");
        let wp_b = root.join("100002");
        fs::create_dir_all(&wp_a).unwrap();
        fs::create_dir_all(&wp_b).unwrap();

        fs::write(
            wp_a.join("project.json"),
            r#"{"title":"Rainy Tokyo","type":"scene","file":"scene.json","preview":"preview.jpg","workshopid":"100001"}"#,
        )
        .unwrap();
        fs::write(wp_a.join("preview.jpg"), b"fakejpg").unwrap();
        fs::write(
            wp_b.join("project.json"),
            r#"{"title":"Cyber Loop","type":"video","file":"loop.mp4"}"#,
        )
        .unwrap();

        let mut res = LibraryScanResult::default();
        let mut seen = HashSet::new();
        scan_root_dir(&root, WallpaperSource::CustomFolder, &mut seen, &mut res);
        assert_eq!(res.entries.len(), 2);
        assert!(res.warnings.is_empty());

        let found_id = res.find_by_id_or_title("100001").expect("find by id");
        assert_eq!(found_id.title, "Rainy Tokyo");
        assert_eq!(found_id.wallpaper_type, WallpaperType::Scene);
        assert!(found_id.preview_path.is_some());

        let found_title = res.find_by_id_or_title("cyber").expect("find by substring");
        assert_eq!(found_title.id, "100002");
        assert_eq!(found_title.wallpaper_type, WallpaperType::Video);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_we_defaultprojects_and_myprojects_from_install_dir() {
        let root = std::env::temp_dir().join("frame_rust_we_myprojects_test");
        let _ = fs::remove_dir_all(&root);
        let default_wp = root
            .join("projects")
            .join("defaultprojects")
            .join("preset_one");
        let my_wp = root
            .join("projects")
            .join("myprojects")
            .join("local_custom");
        fs::create_dir_all(&default_wp).unwrap();
        fs::create_dir_all(&my_wp).unwrap();

        fs::write(
            default_wp.join("project.json"),
            r#"{"title":"Default Preset","type":"scene","file":"scene.json"}"#,
        )
        .unwrap();
        fs::write(
            my_wp.join("project.json"),
            r#"{"title":"My Local Scene","type":"scene","file":"scene.json"}"#,
        )
        .unwrap();

        let mut res = LibraryScanResult::default();
        let mut seen = HashSet::new();
        scan_we_install_projects(&root, &mut seen, &mut res);
        // Scanning the same install dir twice must deduplicate cleanly.
        scan_we_install_projects(&root, &mut seen, &mut res);

        assert_eq!(res.entries.len(), 2);
        let preset = res
            .find_by_id_or_title("Default Preset")
            .expect("default project discovered");
        assert_eq!(preset.source, WallpaperSource::WeDefaultProject);
        let local = res
            .find_by_id_or_title("My Local Scene")
            .expect("myprojects wallpaper discovered");
        assert_eq!(local.source, WallpaperSource::WeMyProject);
        assert_eq!(local.source.label(), "My Project");

        let _ = fs::remove_dir_all(&root);
    }
}
