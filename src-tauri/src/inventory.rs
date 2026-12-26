//! The window can outlive an installation. Match a request against the last
//! scan before acting, even when another folder has since reused the name.
use crate::scanner::SkillInfo;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const STALE: &str = "This installation changed. Refresh the library and try again.";

#[derive(Clone)]
struct Entry {
    root: PathBuf,
    agent: String,
    link: bool,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

impl Entry {
    fn capture(skill: &SkillInfo) -> Option<Self> {
        let metadata = fs::symlink_metadata(&skill.path).ok()?;
        if metadata.is_symlink() != skill.is_symlink {
            return None;
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            root: PathBuf::from(&skill.canonical_path),
            agent: skill.agent.clone(),
            link: skill.is_symlink,
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
            #[cfg(not(unix))]
            created: metadata.created().ok(),
        })
    }

    fn matches(&self, path: &Path) -> bool {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return false;
        };
        if self.link != metadata.is_symlink() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            self.identity == (metadata.dev(), metadata.ino())
        }
        #[cfg(not(unix))]
        {
            self.created == metadata.created().ok()
        }
    }
}

#[derive(Default)]
pub(crate) struct Inventory(Mutex<HashMap<String, Entry>>);

impl Inventory {
    pub(crate) fn replace(&self, skills: &[SkillInfo]) {
        let rows = skills
            .iter()
            .filter_map(|skill| Some((skill.path.clone(), Entry::capture(skill)?)))
            .collect();
        *self.0.lock().unwrap_or_else(|err| err.into_inner()) = rows;
    }

    fn lookup(&self, path: &str) -> Result<Entry, String> {
        self.0
            .lock()
            .map_err(|_| STALE)?
            .get(path)
            .cloned()
            .ok_or_else(|| STALE.to_string())
    }

    pub(crate) fn require(&self, path: &str, agent: Option<&str>) -> Result<(), String> {
        let entry = self.lookup(path)?;
        if agent.is_some_and(|expected| entry.agent != expected)
            || !entry.matches(path.as_ref())
            || fs::canonicalize(path).map_err(|_| STALE)? != entry.root
        {
            return Err(STALE.into());
        }
        Ok(())
    }

    pub(crate) async fn inspect<T: Send + 'static>(
        &self,
        skill: String,
        read: impl FnOnce(&Path, &Path) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let entry = self.lookup(&skill)?;
        tauri::async_runtime::spawn_blocking(move || {
            if !entry.matches(skill.as_ref()) {
                return Err(STALE.into());
            }
            read(skill.as_ref(), &entry.root)
        })
        .await
        .map_err(|error| error.to_string())?
    }
}
