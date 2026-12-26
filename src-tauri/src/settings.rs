use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(test))]
use dirs::config_dir;
#[cfg(not(test))]
pub(crate) use dirs::home_dir;

// Never let a test discover the developer's real settings or skills via
// Windows Known Folders, XDG_CONFIG_HOME or another test's HOME change.
#[cfg(test)]
thread_local! {
    static TEST_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn test_home(value: Option<PathBuf>) -> Option<PathBuf> {
    TEST_HOME.with(|home| home.replace(value))
}

#[cfg(test)]
pub(crate) fn home_dir() -> Option<PathBuf> {
    TEST_HOME.with(|home| home.borrow().clone()).or_else(|| {
        Some(std::env::temp_dir().join(format!("skill-gate-default-{}", std::process::id())))
    })
}

#[cfg(test)]
fn config_dir() -> Option<PathBuf> {
    home_dir().map(|path| path.join(".config"))
}

const APP_CONFIG_DIR_NAME: &str = "skill-gate";
const LEGACY_APP_CONFIG_DIR_NAME: &str = "skill-hub";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct AppInfo {
    pub product_name: String,
    pub version: String,
    pub settings_path: String,
    pub session_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct BrowserSessionState {
    #[serde(default)]
    pub filter: StartupView,
    #[serde(default)]
    pub search: String,
    #[serde(default)]
    pub status_filter: StartupStatusFilter,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[serde(rename = "dark")]
    #[default]
    Dark,
    #[serde(rename = "system")]
    System,
    #[serde(rename = "light")]
    Light,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum StartupView {
    #[default]
    #[serde(rename = "all")]
    All,
    #[serde(rename = "Shared Library")]
    SharedLibrary,
    #[serde(rename = "Claude Code")]
    ClaudeCode,
    #[serde(rename = "Antigravity")]
    Antigravity,
    #[serde(rename = "Codex")]
    Codex,
    #[serde(rename = "Cursor")]
    Cursor,
    #[serde(rename = "Bin")]
    Bin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum StartupStatusFilter {
    #[default]
    #[serde(rename = "all")]
    All,
    #[serde(rename = "symlinked")]
    Symlinked,
    #[serde(rename = "local")]
    Local,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    /// Display-only explanation for a recovered path. Saving a reviewed
    /// configuration clears it, and we never trust it from a settings file.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub folder_warning: Option<String>,
    pub shared_library_path: String,
    pub bin_path: String,
    pub theme_mode: ThemeMode,
    pub reduce_motion: bool,
    pub categorization_enabled: bool,
    pub categorization_base_url: String,
    pub categorization_model: String,
    pub categorization_api_key: String,
    pub categorization_confidence_threshold: f64,
    pub startup_view: StartupView,
    pub startup_status_filter: StartupStatusFilter,
    pub restore_last_session: bool,
    pub confirm_before_uninstall: bool,
    pub confirm_before_batch_migrate: bool,
    pub show_drag_debug_overlay: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            folder_warning: None,
            shared_library_path: default_shared_library_path(),
            bin_path: default_bin_path(),
            theme_mode: ThemeMode::Dark,
            reduce_motion: false,
            categorization_enabled: false,
            categorization_base_url: String::new(),
            categorization_model: String::new(),
            categorization_api_key: String::new(),
            categorization_confidence_threshold: 0.7,
            startup_view: StartupView::All,
            startup_status_filter: StartupStatusFilter::All,
            restore_last_session: true,
            confirm_before_uninstall: true,
            confirm_before_batch_migrate: true,
            show_drag_debug_overlay: false,
        }
    }
}

fn default_shared_library_path() -> String {
    home_dir()
        .unwrap_or_else(|| PathBuf::from("~"))
        .join("SharedSkills")
        .to_string_lossy()
        .to_string()
}

pub(crate) fn default_bin_path() -> String {
    config_root()
        .unwrap_or_else(|_| {
            home_dir()
                .unwrap_or_else(|| PathBuf::from("~"))
                .join(".skill-gate")
        })
        .join("bin")
        .to_string_lossy()
        .to_string()
}

pub(crate) fn config_root() -> Result<PathBuf, String> {
    let base = config_dir().ok_or_else(|| String::from("Failed to resolve config directory"))?;
    let current = base.join(APP_CONFIG_DIR_NAME);
    let legacy = base.join(LEGACY_APP_CONFIG_DIR_NAME);

    if !missing_entry(&current) || missing_entry(&legacy) {
        Ok(current)
    } else {
        Ok(legacy)
    }
}

/// A missing document is normal on first launch. A broken link to that
/// document or a missing backing volume for a linked folder is different.
pub(crate) fn missing_entry(path: &Path) -> bool {
    for entry in path.ancestors() {
        match fs::symlink_metadata(entry) {
            Ok(_) => return entry != path && entry.is_dir(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        }
    }
    false
}

fn ensure_parent_dir(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };

    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "Failed to create config directory '{}': {}",
            parent.display(),
            error
        )
    })
}

/// A reader must see either the previous document or the complete new one.
/// Keep local preferences (including the optional API key) private on disk.
pub(crate) fn save_private_json(path: &Path, data: &impl Serialize) -> Result<(), String> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let bytes = serde_json::to_vec_pretty(data)
        .map_err(|error| format!("Failed to serialize local preferences: {error}"))?;
    let target = if path.is_symlink() {
        fs::canonicalize(path)
            .map_err(|err| format!("Cannot resolve '{}': {err}", path.display()))?
    } else {
        path.to_path_buf()
    };
    ensure_parent_dir(&target)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let (temp, mut file) = loop {
        let temp = target.with_file_name(format!(
            ".skill-gate-{}-{}.tmp",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        match options.open(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Cannot stage '{}': {error}", path.display())),
        }
    };
    let written = file.write_all(&bytes);
    drop(file);
    if let Err(error) = written.and_then(|()| fs::rename(&temp, &target)) {
        let _ = fs::remove_file(&temp);
        return Err(format!("Failed to save '{}': {error}", path.display()));
    }
    Ok(())
}

fn expand_home_prefix(value: &str) -> Result<PathBuf, String> {
    if value == "~" {
        return home_dir().ok_or_else(|| String::from("Failed to resolve home directory"));
    }

    if let Some(rest) = value.strip_prefix("~/") {
        let home = home_dir().ok_or_else(|| String::from("Failed to resolve home directory"))?;
        return Ok(home.join(rest));
    }

    Ok(PathBuf::from(value))
}

fn normalize_absolute_folder_path(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{} folder cannot be empty", label));
    }

    let expanded = expand_home_prefix(trimmed)?;
    if !expanded.is_absolute() {
        return Err(format!("{} folder must be an absolute path", label));
    }

    Ok(expanded.to_string_lossy().to_string())
}

pub(crate) fn normalize_shared_library_path(raw: &str) -> Result<String, String> {
    normalize_absolute_folder_path(raw, "Shared Library")
}

pub(crate) fn normalize_bin_path(raw: &str) -> Result<String, String> {
    normalize_absolute_folder_path(raw, "Bin")
}

pub(crate) fn settings_path() -> Result<PathBuf, String> {
    Ok(config_root()?.join("settings.json"))
}

pub(crate) fn session_path() -> Result<PathBuf, String> {
    Ok(config_root()?.join("session.json"))
}

pub(crate) fn load_settings_from_path(path: &Path) -> Result<AppSettings, String> {
    if missing_entry(path) {
        return Ok(AppSettings::default());
    }

    let content = fs::read_to_string(path)
        .map_err(|error| format!("Failed to read settings '{}': {}", path.display(), error))?;

    let mut settings: AppSettings = serde_json::from_str(&content)
        .map_err(|error| format!("Failed to parse settings '{}': {}", path.display(), error))?;

    let mut invalid = Vec::new();
    settings.shared_library_path = normalize_shared_library_path(&settings.shared_library_path)
        .unwrap_or_else(|_| {
            invalid.push("Shared Library");
            default_shared_library_path()
        });
    settings.bin_path = normalize_bin_path(&settings.bin_path).unwrap_or_else(|_| {
        invalid.push("Bin");
        default_bin_path()
    });
    if !invalid.is_empty() {
        settings.folder_warning = Some(format!(
            "Invalid {} path. Review the suggested folders and save to resume scanning.",
            invalid.join(" and ")
        ));
    }

    Ok(settings)
}

pub(crate) fn load_settings() -> Result<AppSettings, String> {
    let settings = load_settings_from_path(&settings_path()?)?;
    if let Some(warning) = settings.folder_warning {
        return Err(warning);
    }
    Ok(settings)
}

pub(crate) fn save_settings_to_path(
    path: &Path,
    settings: &AppSettings,
) -> Result<AppSettings, String> {
    let mut normalized = settings.clone();
    normalized.folder_warning = None;
    normalized.shared_library_path =
        normalize_shared_library_path(&normalized.shared_library_path)?;
    normalized.bin_path = normalize_bin_path(&normalized.bin_path)?;
    crate::categorizer::validate_preferences(&normalized)?;

    save_private_json(path, &normalized)?;

    Ok(normalized)
}

pub(crate) fn save_settings(settings: &AppSettings) -> Result<AppSettings, String> {
    save_settings_to_path(&settings_path()?, settings)
}

pub(crate) fn load_browser_session_state_from_path(
    path: &Path,
) -> Result<BrowserSessionState, String> {
    if missing_entry(path) {
        return Ok(BrowserSessionState::default());
    }

    let content = fs::read_to_string(path).map_err(|error| {
        format!(
            "Failed to read session state '{}': {}",
            path.display(),
            error
        )
    })?;

    serde_json::from_str(&content).map_err(|error| {
        format!(
            "Failed to parse session state '{}': {}",
            path.display(),
            error
        )
    })
}

pub(crate) fn load_browser_session_state() -> Result<BrowserSessionState, String> {
    load_browser_session_state_from_path(&session_path()?)
}

pub(crate) fn save_browser_session_state_to_path(
    path: &Path,
    state: &BrowserSessionState,
) -> Result<(), String> {
    save_private_json(path, state)
}

pub(crate) fn save_browser_session_state(state: &BrowserSessionState) -> Result<(), String> {
    save_browser_session_state_to_path(&session_path()?, state)
}

#[cfg(test)]
mod tests {
    use super::{
        load_settings_from_path, normalize_bin_path, normalize_shared_library_path,
        save_settings_to_path, AppSettings, ThemeMode,
    };
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("skill-gate-settings-{}-{}", label, unique));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn invalid_classifier_choices_leave_previous_settings_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let initial = AppSettings::default();
        save_settings_to_path(&path, &initial).unwrap();
        for invalid in [-0.01, 1.01, f64::NAN] {
            let draft = AppSettings {
                categorization_confidence_threshold: invalid,
                ..initial.clone()
            };
            assert!(save_settings_to_path(&path, &draft).is_err());
            assert_eq!(load_settings_from_path(&path).unwrap(), initial);
        }
        let incomplete = AppSettings {
            categorization_enabled: true,
            ..initial.clone()
        };
        assert!(save_settings_to_path(&path, &incomplete).is_err());
        assert_eq!(load_settings_from_path(&path).unwrap(), initial);
    }

    #[test]
    fn missing_settings_file_returns_defaults() {
        let temp_path = temp_dir("missing").join("settings.json");
        let loaded = load_settings_from_path(&temp_path).unwrap();
        assert_eq!(loaded, AppSettings::default());
    }

    #[test]
    fn default_settings_use_dark_theme() {
        assert_eq!(AppSettings::default().theme_mode, ThemeMode::Dark);
    }

    #[test]
    fn failed_replacement_cleans_only_the_staged_file() {
        let dir = temp_dir("failed-write");
        let target = dir.join("existing");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), "fixture").unwrap();
        assert!(super::save_private_json(&target, &vec![1, 2]).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(target.join("keep")).unwrap(), "fixture");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn private_settings_keep_an_existing_symbolic_link() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = temp_dir("link");
        let target = dir.join("target.json");
        let alias = dir.join("settings.json");
        fs::write(&target, "{}").unwrap();
        symlink(&target, &alias).unwrap();
        let expected = save_settings_to_path(&alias, &AppSettings::default()).unwrap();
        assert!(alias.is_symlink());
        assert_eq!(load_settings_from_path(&target).unwrap(), expected);
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o077,
            0
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_session_saves_never_leave_a_partial_document() {
        let dir = temp_dir("session");
        let path = dir.join("session.json");
        std::thread::scope(|scope| {
            for index in 1..=12 {
                let path = &path;
                scope.spawn(move || {
                    let state = super::BrowserSessionState {
                        search: "搜尋".repeat(index * 512),
                        ..Default::default()
                    };
                    super::save_browser_session_state_to_path(path, &state).unwrap();
                    let read = super::load_browser_session_state_from_path(path).unwrap();
                    assert!(!read.search.is_empty());
                    assert_eq!(read.search.chars().count() % 1024, 0);
                });
            }
        });
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn home_prefixed_shared_library_path_is_expanded_and_trimmed() {
        let normalized = normalize_shared_library_path("  ~/SharedSkills  ").unwrap();
        assert!(
            Path::new(&normalized).is_absolute(),
            "shared library path should be absolute after normalization"
        );
        assert!(
            normalized.ends_with("SharedSkills"),
            "normalized path should keep the requested folder name"
        );
    }

    #[test]
    fn home_prefixed_bin_path_is_expanded_and_trimmed() {
        let normalized = normalize_bin_path("  ~/SkillBin  ").unwrap();
        assert!(
            Path::new(&normalized).is_absolute(),
            "Bin path should be absolute after normalization"
        );
        assert!(
            normalized.ends_with("SkillBin"),
            "normalized path should keep the requested Bin folder name"
        );
    }

    #[test]
    fn save_settings_normalizes_the_shared_library_path() {
        let path = temp_dir("save").join("settings.json");
        let settings = AppSettings {
            shared_library_path: String::from("~/SharedSkills"),
            ..AppSettings::default()
        };

        let saved = save_settings_to_path(&path, &settings).unwrap();
        assert!(Path::new(&saved.shared_library_path).is_absolute());
        assert!(path.exists(), "settings file should be written");
    }

    #[test]
    fn save_settings_normalizes_the_bin_path() {
        let path = temp_dir("save-bin").join("settings.json");
        let settings = AppSettings {
            bin_path: String::from("~/SkillBin"),
            ..AppSettings::default()
        };

        let saved = save_settings_to_path(&path, &settings).unwrap();
        assert!(Path::new(&saved.bin_path).is_absolute());
        assert!(
            saved.bin_path.ends_with("SkillBin"),
            "custom Bin folder should be persisted after normalization"
        );
    }

    #[test]
    fn load_settings_falls_back_when_bin_path_is_invalid() {
        let path = temp_dir("load-bin").join("settings.json");
        let settings = AppSettings {
            bin_path: String::from("/tmp/SkillBin"),
            ..AppSettings::default()
        };
        let mut content = serde_json::to_value(settings).unwrap();
        content["bin_path"] = serde_json::Value::String(String::from("relative-bin"));
        fs::write(&path, serde_json::to_string_pretty(&content).unwrap()).unwrap();

        let loaded = load_settings_from_path(&path).unwrap();

        assert_eq!(loaded.bin_path, AppSettings::default().bin_path);
        assert!(loaded.folder_warning.as_ref().unwrap().contains("Bin"));
        let saved = save_settings_to_path(&path, &loaded).unwrap();
        assert_eq!(saved.folder_warning, None);
        assert!(!fs::read_to_string(path).unwrap().contains("folder_warning"));
    }
}
