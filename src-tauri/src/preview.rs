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
const UNAVAILABLE: &str = "Preview unavailable. Reveal the original in Finder.";
const TOO_LARGE: &str = "Too large to preview. Reveal the original in Finder.";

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

    pub(crate) fn lookup(&self, skill: &str) -> Result<PathBuf, String> {
        self.0
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .get(skill)
            .cloned()
            .ok_or_else(|| UNAVAILABLE.to_string())
    }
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
    let root = fs::canonicalize(skill_path).map_err(|_| UNAVAILABLE)?;
    if root != expected_root || !root.join("SKILL.md").is_file() {
        return Err(UNAVAILABLE.to_string());
    }
    let mut path = root.clone();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(UNAVAILABLE.to_string());
        };
        if name.to_string_lossy().starts_with('.') {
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
