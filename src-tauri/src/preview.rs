//! Read bounded previews for files in the most recent library inventory.
//! The WebView never needs a filesystem-wide asset protocol scope.
use crate::scanner::SkillInfo;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

const TEXT_LIMIT: u64 = 512 * 1024;
const MEDIA_LIMIT: u64 = 8 * 1024 * 1024;
const INSTRUCTIONS_LIMIT: u64 = 2 * 1024 * 1024;
const MAX_FILES: usize = 2048;
const MAX_ENTRIES: usize = 16_384;
const MAX_PATH_BYTES: usize = 1024 * 1024;
const UNAVAILABLE: &str = "Preview unavailable. Reveal the original in Finder.";
const TOO_LARGE: &str = "Too large to preview. Reveal the original in Finder.";
const TOO_MANY: &str = "Too many files to preview. Reveal the folder in Finder.";

#[derive(Default)]
pub(crate) struct PreviewRoots(Mutex<HashMap<String, PathBuf>>);

impl PreviewRoots {
    pub(crate) fn replace(&self, skills: &[SkillInfo]) {
        let roots = skills
            .iter()
            .map(|skill| (skill.path.clone(), PathBuf::from(&skill.canonical_path)))
            .collect();
        *self.0.lock().unwrap_or_else(|err| err.into_inner()) = roots;
    }

    fn lookup(&self, skill: &str) -> Result<PathBuf, String> {
        self.0
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .get(skill)
            .cloned()
            .ok_or_else(|| UNAVAILABLE.to_string())
    }

    pub(crate) async fn inspect<T: Send + 'static>(
        &self,
        skill: String,
        read: impl FnOnce(&Path, &Path) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let expected = self.lookup(&skill)?;
        tauri::async_runtime::spawn_blocking(move || read(skill.as_ref(), &expected))
            .await
            .map_err(|error| error.to_string())?
    }
}

fn checked_root(skill_path: &Path, expected: &Path) -> Result<PathBuf, String> {
    let root = fs::canonicalize(skill_path).map_err(|_| UNAVAILABLE)?;
    if root != expected || !fs::symlink_metadata(root.join("SKILL.md")).is_ok_and(|m| m.is_file()) {
        return Err(UNAVAILABLE.to_string());
    }
    Ok(root)
}

fn visible(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    !name.starts_with('.') && !matches!(name.as_ref(), "node_modules" | "__pycache__")
}

pub(crate) fn content(skill: &Path, expected: &Path) -> Result<String, String> {
    let root = checked_root(skill, expected)?;
    let bytes = read_file(&root.join("SKILL.md"), INSTRUCTIONS_LIMIT)?;
    String::from_utf8(bytes)
        .map_err(|_| "SKILL.md is not UTF-8. Reveal the original in Finder.".into())
}

pub(crate) fn files(skill: &Path, expected: &Path) -> Result<Vec<String>, String> {
    let root = checked_root(skill, expected)?;
    let mut pending = vec![root.clone()];
    let mut files = Vec::new();
    let mut path_bytes = 0;
    let mut visited = 0;
    // Do not recurse on the stack, walk dependency trees, or silently return
    // a partial list that looks like an exhaustive inventory.
    while let Some(dir) = pending.pop() {
        if fs::canonicalize(&dir).map_err(|_| UNAVAILABLE)? != dir {
            return Err(UNAVAILABLE.into());
        }
        for result in fs::read_dir(dir).map_err(|_| UNAVAILABLE)? {
            visited += 1;
            if visited > MAX_ENTRIES {
                return Err(TOO_MANY.into());
            }
            let entry = result.map_err(|_| UNAVAILABLE)?;
            if !visible(&entry.file_name()) {
                continue;
            }
            let kind = entry.file_type().map_err(|_| UNAVAILABLE)?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                let path = entry.path();
                let relative = path
                    .strip_prefix(&root)
                    .map_err(|_| UNAVAILABLE)?
                    .to_str()
                    .ok_or(UNAVAILABLE)?;
                path_bytes += relative.len();
                if files.len() >= MAX_FILES || path_bytes > MAX_PATH_BYTES {
                    return Err(TOO_MANY.into());
                }
                files.push(format!(
                    "📄 {}",
                    relative.replace(std::path::MAIN_SEPARATOR, "/")
                ));
            }
        }
    }
    files.sort();
    Ok(files)
}

fn size_limit(relative: &Path) -> Result<u64, String> {
    let extension = relative
        .extension()
        .and_then(|s| s.to_str())
        .ok_or(UNAVAILABLE)?;
    match extension.to_ascii_lowercase().as_str() {
        "avif" | "bmp" | "gif" | "jpeg" | "jpg" | "png" | "svg" | "webp" | "pdf" => Ok(MEDIA_LIMIT),
        "md" | "markdown" | "txt" | "log" | "rtf" | "css" | "html" | "js" | "jsx" | "json"
        | "mjs" | "py" | "rs" | "sh" | "ts" | "tsx" | "csv" | "toml" | "xml" | "yaml" | "yml" => {
            Ok(TEXT_LIMIT)
        }
        _ => Err(UNAVAILABLE.to_string()),
    }
}

pub(crate) fn read(
    skill_path: &Path,
    expected_root: &Path,
    relative: &Path,
) -> Result<Vec<u8>, String> {
    let limit = size_limit(relative)?;
    let root = checked_root(skill_path, expected_root)?;
    let mut path = root.clone();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(UNAVAILABLE.to_string());
        };
        if !visible(name) {
            return Err(UNAVAILABLE.to_string());
        }
        path.push(name);
        let entry = fs::symlink_metadata(&path).map_err(|_| UNAVAILABLE)?;
        if entry.file_type().is_symlink() {
            return Err(UNAVAILABLE.to_string());
        }
    }
    if !path.is_file() || !fs::canonicalize(&path).is_ok_and(|p| p.starts_with(&root)) {
        return Err(UNAVAILABLE.to_string());
    }
    read_file(&path, limit)
}

fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|_| UNAVAILABLE)?;
    if file.metadata().map_err(|_| UNAVAILABLE)?.len() > limit {
        return Err(TOO_LARGE.to_string());
    }
    // Bound the read even if the file grows after the metadata check.
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNAVAILABLE)?;
    if bytes.len() as u64 > limit {
        return Err(TOO_LARGE.to_string());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listing_limit_does_not_hide_instructions_or_return_a_partial_list() {
        let home = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(home.path()).unwrap();
        fs::write(root.join("SKILL.md"), "說明").unwrap();
        for index in 1..MAX_FILES {
            fs::File::create(root.join(format!("image-{index}.png"))).unwrap();
        }
        assert_eq!(files(&root, &root).unwrap().len(), MAX_FILES);
        fs::File::create(root.join("extra.txt")).unwrap();
        assert_eq!(files(&root, &root).unwrap_err(), TOO_MANY);
        assert_eq!(content(&root, &root).unwrap(), "說明");
    }

    #[test]
    fn non_utf8_instructions_do_not_block_the_other_visible_files() {
        let home = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(home.path()).unwrap();
        fs::write(root.join("SKILL.md"), [255]).unwrap();
        fs::write(root.join("notes.md"), "still available").unwrap();
        assert!(content(&root, &root).unwrap_err().contains("UTF-8"));
        assert_eq!(files(&root, &root).unwrap(), ["📄 SKILL.md", "📄 notes.md"]);
    }

    #[cfg(unix)]
    #[test]
    fn linked_instructions_or_a_changed_alias_cannot_supply_detail_data() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(home.path()).unwrap();
        let root = base.join("example");
        let other = base.join("other");
        let link = base.join("agent");
        for dir in [&root, &other] {
            fs::create_dir(dir).unwrap();
            fs::write(dir.join("SKILL.md"), "text").unwrap();
        }
        symlink(&root, &link).unwrap();
        assert!(content(&link, &root).is_ok());
        assert!(files(&link, &root).is_ok());
        assert!(content(&link, &other).is_err());
        assert!(files(&link, &other).is_err());
        fs::remove_file(root.join("SKILL.md")).unwrap();
        symlink(other.join("SKILL.md"), root.join("SKILL.md")).unwrap();
        assert!(content(&link, &root).is_err());
        assert!(files(&link, &root).is_err());
    }
}
