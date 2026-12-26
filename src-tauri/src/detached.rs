//! Local choices for individual agent links moved to the Bin.
//! A missing link alone cannot distinguish a removal from a broken installation.
use crate::settings;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static CHANGE: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RemovedLink {
    library: PathBuf,
    target: PathBuf,
    bin_entry: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct DetachedLinks {
    links: BTreeMap<PathBuf, RemovedLink>,
}

impl DetachedLinks {
    fn path() -> Result<PathBuf, String> {
        Ok(settings::config_root()?.join("detached-links.json"))
    }

    pub(crate) fn load() -> Result<Self, String> {
        let path = Self::path()?;
        match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)
                .map_err(|err| format!("Cannot read removed link preferences: {err}")),
            Err(err)
                if err.kind() == std::io::ErrorKind::NotFound && settings::missing_entry(&path) =>
            {
                Ok(Self::default())
            }
            Err(err) => Err(format!("Cannot open removed link preferences: {err}")),
        }
    }

    pub(crate) fn contains(&self, link: &Path, library: &Path) -> bool {
        self.links
            .get(link)
            .is_some_and(|item| item.library == library)
    }

    pub(crate) fn original_name(&self, bin: &Path, agent: &Path) -> Option<&OsStr> {
        if !bin.is_symlink() {
            return None;
        }
        let target = fs::canonicalize(bin).ok()?;
        self.links.iter().find_map(|(path, item)| {
            if item.bin_entry == bin && item.target == target && path.parent() == Some(agent) {
                path.file_name()
            } else {
                None
            }
        })
    }

    // Make the choice durable before removing an agent's live link, and undo
    // that change if the filesystem operation could not complete.
    fn change(
        link: &Path,
        choice: Option<RemovedLink>,
        operation: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let _guard = CHANGE
            .lock()
            .map_err(|_| "Link preferences are unavailable")?;
        let mut current = Self::load()?;
        if current.links.get(link) == choice.as_ref() {
            return operation();
        }
        let path = Self::path()?;
        let previous = match choice {
            Some(value) => current.links.insert(link.to_path_buf(), value),
            None => current.links.remove(link),
        };
        settings::save_private_json(&path, &current)?;
        if let Err(error) = operation() {
            match previous {
                Some(value) => {
                    current.links.insert(link.to_path_buf(), value);
                }
                None => {
                    current.links.remove(link);
                }
            }
            settings::save_private_json(&path, &current)
                .map_err(|restore| format!("{error}. Cannot restore link preference: {restore}"))?;
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn remove(
        link: &Path,
        library: &Path,
        target: &Path,
        bin_entry: &Path,
        operation: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        Self::change(
            link,
            Some(RemovedLink {
                library: library.to_path_buf(),
                target: target.to_path_buf(),
                bin_entry: bin_entry.to_path_buf(),
            }),
            operation,
        )
    }

    pub(crate) fn restore(
        link: &Path,
        operation: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        Self::change(link, None, operation)
    }
}
