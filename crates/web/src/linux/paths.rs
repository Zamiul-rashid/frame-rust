//! Windows-authored wallpaper paths on a case-sensitive file system.

use std::fs;
use std::path::{Path, PathBuf};

/// Finds `relative` under `root` the way NTFS would: `\` separates like `/`, and a component
/// that does not exist is matched ignoring case (the first name in sort order wins).
///
/// An exact match is preferred. `..` and empty results give `None`. Callers that serve the file
/// must still confine the canonical result to the root, because a component may be a symlink.
pub(crate) fn find_in_root(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    let mut found_any = false;
    for name in relative.split(['/', '\\']) {
        match name {
            "" | "." => continue,
            ".." => return None,
            name if name.contains('\0') => return None,
            _ => {}
        }
        let exact = path.join(name);
        path = if exact.symlink_metadata().is_ok() {
            exact
        } else {
            let wanted = name.to_lowercase();
            let mut matches: Vec<PathBuf> = fs::read_dir(&path)
                .ok()?
                .filter_map(|entry| entry.ok())
                .filter(|e| e.file_name().to_string_lossy().to_lowercase() == wanted)
                .map(|e| e.path())
                .collect();
            matches.sort();
            matches.into_iter().next()?
        };
        found_any = true;
    }
    found_any.then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_wrong_case_and_backslash_paths_but_never_parents() {
        let root = std::env::temp_dir().join(format!("frame_web_paths_{}", std::process::id()));
        fs::create_dir_all(root.join("Images")).expect("create");
        fs::write(root.join("Images/BG.PNG"), "x").expect("write");
        let expected = Some(root.join("Images/BG.PNG"));
        assert_eq!(find_in_root(&root, "Images/BG.PNG"), expected);
        assert_eq!(find_in_root(&root, "images/bg.png"), expected);
        assert_eq!(find_in_root(&root, r".\images\Bg.png"), expected);
        assert_eq!(find_in_root(&root, "images/none.png"), None);
        assert_eq!(find_in_root(&root, "images/../Images/BG.PNG"), None);
        assert_eq!(find_in_root(&root, r"..\x"), None);
        assert_eq!(find_in_root(&root, ""), None);
        let _ = fs::remove_dir_all(&root);
    }
}
