use crate::categorizer;
use crate::detached::DetachedLinks;
use crate::settings;
use crate::transfer::{self, copy_dir_recursive, replace_entry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const SHARED_LIBRARY_CATEGORY_SLUGS: &[&str] = &[
    "document-processing",
    "development-code-tools",
    "data-analysis",
    "business-marketing",
    "communication-writing",
    "creative-media",
    "productivity-organization",
    "collaboration-project-management",
    "security-systems",
    "uncategorized",
];
const SKILL_GATE_METADATA_FILE: &str = ".skill-gate.json";
const LEGACY_SKILL_HUB_METADATA_FILE: &str = ".skill-hub.json";
const BIN_AGENT_NAME: &str = "Bin";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CategoryAssignmentMode {
    Auto,
    Manual,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct CategoryAssignment {
    pub mode: Option<CategoryAssignmentMode>,
    pub slug: Option<String>,
    pub confidence: Option<f64>,
    pub classified_at: Option<String>,
    pub reason: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct SkillGateMetadata {
    pub category_assignment: Option<CategoryAssignment>,
}

/// Represents a single discovered skill
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub path: String,
    pub canonical_path: String,
    pub agent: String,
    pub is_symlink: bool,
    #[serde(default)]
    pub managed_by_magpie: bool,
    pub category: Option<String>,
    pub category_assignment_mode: Option<CategoryAssignmentMode>,
    pub category_confidence: Option<f64>,
    pub category_classified_at: Option<String>,
    pub version: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct SkillFrontmatter {
    name: Option<String>,
    description: Option<String>,
    version: Option<String>,
    source: Option<String>,
}

pub(crate) fn is_valid_shared_library_category_slug(value: &str) -> bool {
    SHARED_LIBRARY_CATEGORY_SLUGS.contains(&value)
}

fn normalize_skill_gate_metadata(mut metadata: SkillGateMetadata) -> SkillGateMetadata {
    let Some(assignment) = metadata.category_assignment.as_mut() else {
        return metadata;
    };

    let Some(slug) = assignment.slug.as_deref() else {
        metadata.category_assignment = None;
        return metadata;
    };

    if !is_valid_shared_library_category_slug(slug) || assignment.mode.is_none() {
        metadata.category_assignment = None;
    }

    metadata
}

fn parse_skill_gate_metadata(content: &str) -> SkillGateMetadata {
    serde_json::from_str::<SkillGateMetadata>(content)
        .map(normalize_skill_gate_metadata)
        .unwrap_or_default()
}

/// Prefer the current document. A missing file can fall back to a legacy
/// one. An unreadable document needs review before changing this skill.
fn metadata_document(dir: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    const LIMIT: u64 = 1024 * 1024;
    for name in [SKILL_GATE_METADATA_FILE, LEGACY_SKILL_HUB_METADATA_FILE] {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("Cannot inspect '{}': {err}", path.display())),
            Ok(entry) if !entry.is_file() => {
                return Err(format!(
                    "Expected regular skill metadata at '{}'",
                    path.display()
                ));
            }
            Ok(_) => {}
        }
        let mut content = String::new();
        fs::File::open(&path)
            .and_then(|file| file.take(LIMIT + 1).read_to_string(&mut content))
            .map_err(|err| format!("Cannot read '{}': {err}", path.display()))?;
        if content.len() as u64 > LIMIT {
            return Err(format!(
                "Skill metadata exceeds 1 MiB at '{}'",
                path.display()
            ));
        }
        return Ok(Some(content));
    }
    Ok(None)
}

fn read_skill_gate_metadata(skill_dir: &Path) -> SkillGateMetadata {
    metadata_document(skill_dir)
        .ok()
        .flatten()
        .map(|text| parse_skill_gate_metadata(&text))
        .unwrap_or_default()
}

type MetadataFields = serde_json::Map<String, serde_json::Value>;

fn editable_metadata(skill_dir: &Path) -> Result<MetadataFields, String> {
    match metadata_document(skill_dir)? {
        Some(content) => serde_json::from_str(&content)
            .map_err(|err| format!("Check skill metadata in '{}': {err}", skill_dir.display())),
        None => Ok(MetadataFields::new()),
    }
}

fn write_skill_gate_metadata(skill_dir: &Path, metadata: &SkillGateMetadata) -> Result<(), String> {
    let mut fields = editable_metadata(skill_dir)?;
    let update = serde_json::to_value(&metadata.category_assignment)
        .map_err(|err| format!("Cannot serialize category assignment: {err}"))?;
    let saved = fields
        .entry("category_assignment")
        .or_insert(serde_json::Value::Null);
    match (saved, update) {
        (serde_json::Value::Object(current), serde_json::Value::Object(new)) => current.extend(new),
        (current, new) => *current = new,
    }
    // Keep any legacy file available for recovery and write only the
    // current document. The next scan prefers the current file.
    settings::save_private_json(&skill_dir.join(SKILL_GATE_METADATA_FILE), &fields)
}

fn write_category_assignment(
    skill_dir: &Path,
    mode: CategoryAssignmentMode,
    slug: &str,
    confidence: Option<f64>,
    reason: Option<String>,
    model: Option<String>,
) -> Result<(), String> {
    write_skill_gate_metadata(
        skill_dir,
        &SkillGateMetadata {
            category_assignment: Some(CategoryAssignment {
                mode: Some(mode),
                slug: Some(slug.to_string()),
                confidence,
                classified_at: None,
                reason,
                model,
            }),
        },
    )
}

/// Known agent configurations
struct AgentConfig {
    name: &'static str,
    skills_path: PathBuf,
    recursive: bool,
    managed: bool,
}

impl AgentConfig {
    fn new(name: &'static str, skills_path: PathBuf, recursive: bool) -> Self {
        Self {
            name,
            managed: managed_location(&skills_path),
            skills_path,
            recursive,
        }
    }
}

fn get_agent_configs(settings: &settings::AppSettings) -> Vec<AgentConfig> {
    let home = settings::home_dir().unwrap_or_default();
    vec![
        AgentConfig::new(
            "Shared Library",
            PathBuf::from(&settings.shared_library_path),
            true,
        ),
        AgentConfig::new("Claude Code", home.join(".claude").join("skills"), false),
        AgentConfig::new(
            "Antigravity",
            home.join(".gemini").join("antigravity").join("skills"),
            false,
        ),
        AgentConfig::new("Codex", home.join(".codex").join("skills"), true),
        AgentConfig::new("Cursor", home.join(".cursor").join("skills"), false),
    ]
}

fn strip_wrapping_quotes(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 {
        let starts_with_double = trimmed.starts_with('"') && trimmed.ends_with('"');
        let starts_with_single = trimmed.starts_with('\'') && trimmed.ends_with('\'');
        if starts_with_double || starts_with_single {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }

    trimmed.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockScalarStyle {
    Folded,
    Literal,
}

fn leading_whitespace_count(line: &str) -> usize {
    line.chars().take_while(|char| char.is_whitespace()).count()
}

fn parse_block_scalar_style(value: &str) -> Option<BlockScalarStyle> {
    match value.trim().chars().next() {
        Some('>') => Some(BlockScalarStyle::Folded),
        Some('|') => Some(BlockScalarStyle::Literal),
        _ => None,
    }
}

fn fold_block_scalar_lines(lines: &[String]) -> String {
    let mut folded = String::new();
    let mut previous_was_blank = false;

    for line in lines {
        if line.is_empty() {
            if !folded.is_empty() && !folded.ends_with('\n') {
                folded.push('\n');
            }
            previous_was_blank = true;
            continue;
        }

        if !folded.is_empty() && !folded.ends_with('\n') && !previous_was_blank {
            folded.push(' ');
        }

        folded.push_str(line);
        previous_was_blank = false;
    }

    folded.trim().to_string()
}

fn collect_block_scalar(
    lines: &[&str],
    start_index: usize,
    parent_indent: usize,
) -> (Vec<String>, usize) {
    let mut collected = Vec::new();
    let mut index = start_index;

    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }

        let indent = leading_whitespace_count(line);
        if !trimmed.is_empty() && indent <= parent_indent {
            break;
        }

        collected.push(line.to_string());
        index += 1;
    }

    if collected.is_empty() {
        return (Vec::new(), index);
    }

    let content_indent = collected
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| leading_whitespace_count(line))
        .min()
        .unwrap_or(parent_indent + 1);

    let normalized = collected
        .into_iter()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                line.chars().skip(content_indent).collect::<String>()
            }
        })
        .collect();

    (normalized, index)
}

fn parse_skill_frontmatter(content: &str) -> SkillFrontmatter {
    let mut metadata = SkillFrontmatter::default();
    let mut document = content.trim_start_matches('\u{feff}').lines();
    if document.next().map(str::trim) != Some("---") {
        return metadata;
    }
    let lines: Vec<&str> = document
        .take_while(|line| line.trim_end() != "---")
        .collect();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if line.starts_with(char::is_whitespace) {
            index += 1;
            continue;
        }

        let Some((key, raw_value)) = line.split_once(':') else {
            index += 1;
            continue;
        };

        let key = key.trim();
        let raw_value = raw_value.trim_start();

        if let Some(style) = parse_block_scalar_style(raw_value) {
            let (block_lines, next_index) =
                collect_block_scalar(&lines, index + 1, leading_whitespace_count(line));
            let value = match style {
                BlockScalarStyle::Folded => fold_block_scalar_lines(&block_lines),
                BlockScalarStyle::Literal => block_lines.join("\n").trim().to_string(),
            };

            match key {
                "name" => metadata.name = Some(value),
                "description" => metadata.description = Some(value),
                "version" => metadata.version = Some(value),
                "source" => metadata.source = Some(value),
                _ => {}
            }

            index = next_index;
            continue;
        }

        let value = strip_wrapping_quotes(raw_value);
        match key {
            "name" => metadata.name = Some(value),
            "description" => metadata.description = Some(value),
            "version" => metadata.version = Some(value),
            "source" => metadata.source = Some(value),
            _ => {}
        }

        index += 1;
    }

    metadata
}

fn fallback_description(content: &str) -> Option<String> {
    let mut in_frontmatter = false;

    for line in content.trim_start_matches('\u{feff}').lines() {
        let trimmed = line.trim();
        if trimmed == "---" {
            in_frontmatter = !in_frontmatter;
            continue;
        }

        if in_frontmatter || trimmed.is_empty() {
            continue;
        }

        return Some(trimmed.to_string());
    }

    None
}

// One inventory owns one cache. Aliases share file reads, never display paths
// or folder-derived fallback names. The next refresh reads fresh metadata.
type MetadataCache = HashMap<PathBuf, (SkillFrontmatter, Option<CategoryAssignment>)>;

pub(crate) fn read_text_prefix(path: &Path, limit: usize) -> Option<String> {
    use std::io::Read;
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(error)
            if error.utf8_error().error_len().is_none() && error.as_bytes().len() == limit =>
        {
            let end = error.utf8_error().valid_up_to();
            let mut bytes = error.into_bytes();
            bytes.truncate(end);
            String::from_utf8(bytes).ok()
        }
        Err(_) => None,
    }
}

fn read_skill_metadata(skill_dir: &Path) -> SkillFrontmatter {
    let Some(content) = read_text_prefix(&skill_dir.join("SKILL.md"), 128 * 1024) else {
        return SkillFrontmatter::default();
    };

    let mut metadata = parse_skill_frontmatter(&content);
    if metadata.description.is_none() {
        metadata.description = fallback_description(&content);
    }
    metadata
}

fn file_contents_match(left: &Path, right: &Path) -> Result<bool, String> {
    use std::io::Read;

    fn compare(left: &mut fs::File, right: &mut fs::File) -> std::io::Result<bool> {
        let mut remaining = left.metadata()?.len();
        if right.metadata()?.len() != remaining {
            return Ok(false);
        }
        let mut a = [0_u8; 64 * 1024];
        let mut b = [0_u8; 64 * 1024];
        while remaining > 0 {
            let count = remaining.min(a.len() as u64) as usize;
            left.read_exact(&mut a[..count])?;
            right.read_exact(&mut b[..count])?;
            if a[..count] != b[..count] {
                return Ok(false);
            }
            remaining -= count as u64;
        }
        // A growing file is no longer the copy that was inspected.
        Ok(left.read(&mut a[..1])? == 0 && right.read(&mut b[..1])? == 0)
    }

    let open = |path: &Path| {
        fs::File::open(path).map_err(|e| format!("Cannot open '{}': {e}", path.display()))
    };
    compare(&mut open(left)?, &mut open(right)?).map_err(|e| {
        format!(
            "Cannot compare '{}' and '{}': {e}",
            left.display(),
            right.display()
        )
    })
}

fn directories_match(left: &Path, right: &Path) -> Result<bool, String> {
    if !left.is_dir() || !right.is_dir() {
        return Ok(false);
    }

    let read_entries = |path: &Path| -> Result<BTreeMap<std::ffi::OsString, PathBuf>, String> {
        let mut entries = BTreeMap::new();
        for entry in fs::read_dir(path)
            .map_err(|e| format!("Failed to read directory '{}': {}", path.display(), e))?
        {
            let entry = entry
                .map_err(|e| format!("Failed to read entry in '{}': {}", path.display(), e))?;
            entries.insert(entry.file_name(), entry.path());
        }
        Ok(entries)
    };

    let left_entries = read_entries(left)?;
    let right_entries = read_entries(right)?;
    if left_entries.len() != right_entries.len() {
        return Ok(false);
    }

    for (name, left_path) in left_entries {
        let Some(right_path) = right_entries.get(&name) else {
            return Ok(false);
        };

        let left_meta = fs::symlink_metadata(&left_path)
            .map_err(|e| format!("Failed to stat '{}': {}", left_path.display(), e))?;
        let right_meta = fs::symlink_metadata(right_path)
            .map_err(|e| format!("Failed to stat '{}': {}", right_path.display(), e))?;

        if left_meta.file_type().is_dir() && right_meta.file_type().is_dir() {
            if !directories_match(&left_path, right_path)? {
                return Ok(false);
            }
            continue;
        }

        if left_meta.file_type().is_file() && right_meta.file_type().is_file() {
            if !file_contents_match(&left_path, right_path)? {
                return Ok(false);
            }
            continue;
        }

        return Ok(false);
    }

    Ok(true)
}

// Magpie owns these registrations. A refresh must not copy them into a local
// folder, claim them as shared sources or replace an offline managed link.
fn magpie_library_path(path: &Path) -> bool {
    path.ancestors()
        .any(|root| root.ends_with("magpie/library/skills"))
}

fn managed_registration(link: &Path, canonical: &Path) -> bool {
    magpie_library_path(link)
        || magpie_library_path(canonical)
        || fs::read_link(link).is_ok_and(|target| magpie_library_path(&target))
}

/// Resolve an existing parent as well as the final component. A folder
/// configured as a destination may itself be a link, or not yet exist.
fn managed_location(path: &Path) -> bool {
    if magpie_library_path(path) {
        return true;
    }
    for ancestor in path.ancestors() {
        if let Ok(actual) = fs::canonicalize(ancestor) {
            if magpie_library_path(&actual) {
                return true;
            }
            if !ancestor.is_symlink() {
                return false;
            }
        }
        if fs::read_link(ancestor).is_ok_and(|target| magpie_library_path(&target)) {
            return true;
        }
    }
    false
}

fn require_unmanaged(path: &Path) -> Result<(), String> {
    if managed_location(path) {
        return Err(format!(
            "Managed by Magpie. Change this registration in Magpie: {}",
            path.display()
        ));
    }
    Ok(())
}

fn scanner_artifact(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|v| v.to_str()) else {
        return true;
    };
    let reserved = |suffix: &str| {
        name.ends_with(suffix)
            || name.rsplit_once('-').is_some_and(|(prefix, number)| {
                prefix.ends_with(suffix)
                    && !number.is_empty()
                    && number.bytes().all(|b| b.is_ascii_digit())
            })
    };
    name.starts_with('.') || reserved(".skill-gate-local-backup")
}

fn has_instructions(path: &Path) -> bool {
    fs::symlink_metadata(path.join("SKILL.md")).is_ok_and(|entry| entry.is_file())
}

fn require_current_skill(path: &Path) -> Result<(), String> {
    if scanner_artifact(path) || !has_instructions(path) {
        return Err(
            "This folder no longer contains a regular SKILL.md. Refresh the library.".into(),
        );
    }
    Ok(())
}

fn external_sources_by_name<'a>(
    skills: &'a [SkillInfo],
    shared_root: &Path,
) -> HashMap<&'a str, HashSet<PathBuf>> {
    let mut sources: HashMap<&str, HashSet<PathBuf>> = HashMap::new();
    let shared = fs::canonicalize(shared_root).unwrap_or_else(|_| shared_root.to_path_buf());
    for skill in skills
        .iter()
        .filter(|s| s.is_symlink && s.agent != "Shared Library" && s.agent != BIN_AGENT_NAME)
    {
        let canonical = Path::new(&skill.canonical_path);
        if !canonical.starts_with(&shared)
            && !managed_registration(Path::new(&skill.path), canonical)
            && canonical.is_dir()
        {
            sources
                .entry(&skill.name)
                .or_default()
                .insert(canonical.to_path_buf());
        }
    }
    sources
}

fn relink_shared_skill_to_external_source(
    shared_skill_path: &Path,
    external_source: &Path,
) -> Result<(), String> {
    replace_entry(shared_skill_path, None, |ready| {
        create_directory_symlink(external_source, ready)?;
        if !ready.is_dir() || !ready.join("SKILL.md").is_file() {
            return Err(format!(
                "External skill is unavailable: {}",
                external_source.display()
            ));
        }
        Ok(())
    })
}

fn repair_shared_library_sources_from_agent_symlinks(
    skills: &[SkillInfo],
    shared_root: &Path,
) -> Result<usize, String> {
    let sources = external_sources_by_name(skills, shared_root);
    let mut repaired = 0;
    for shared_skill in skills
        .iter()
        .filter(|s| s.agent == "Shared Library" && !s.is_symlink)
    {
        let Some(candidates) = sources.get(shared_skill.name.as_str()) else {
            continue;
        };
        if candidates.len() != 1 {
            continue;
        }
        let external_source = candidates.iter().next().expect("one source");
        let shared_skill_path = Path::new(&shared_skill.path);
        if magpie_library_path(Path::new(&shared_skill.canonical_path))
            || shared_skill_path.is_symlink()
            || !directories_match(shared_skill_path, external_source)?
        {
            continue;
        }
        relink_shared_skill_to_external_source(shared_skill_path, external_source)?;
        repaired += 1;
    }
    Ok(repaired)
}

fn migrate_legacy_symlink_to_local_copy(
    link_path: &Path,
    shared_root: &Path,
    shared_targets: &HashSet<PathBuf>,
) -> Result<bool, String> {
    if !link_path.is_symlink() {
        return Ok(false);
    }

    let canonical_target = match fs::canonicalize(link_path) {
        Ok(path) => path,
        Err(_) => return Ok(false),
    };

    if is_path_in_shared_library(&canonical_target, shared_root)
        || shared_targets.contains(&canonical_target)
        || managed_registration(link_path, &canonical_target)
        || managed_location(link_path)
        || !canonical_target.is_dir()
    {
        return Ok(false);
    }

    replace_entry(link_path, None, |ready| {
        copy_dir_recursive(&canonical_target, ready).map_err(|err| {
            format!(
                "Cannot copy legacy skill '{}': {err}",
                canonical_target.display()
            )
        })
    })?;
    Ok(true)
}

fn normalize_legacy_agent_symlinks(
    skills: &[SkillInfo],
    shared_root: &Path,
) -> Result<usize, String> {
    let shared_targets = skills
        .iter()
        .filter(|s| s.agent == "Shared Library")
        .map(|s| PathBuf::from(&s.canonical_path))
        .collect::<HashSet<_>>();
    let mut migrated = 0;
    for skill in skills
        .iter()
        .filter(|s| s.is_symlink && s.agent != "Shared Library" && s.agent != BIN_AGENT_NAME)
    {
        if shared_targets.contains(Path::new(&skill.canonical_path)) {
            continue;
        }
        match migrate_legacy_symlink_to_local_copy(
            Path::new(&skill.path),
            shared_root,
            &shared_targets,
        ) {
            Ok(true) => migrated += 1,
            Ok(false) => {}
            Err(error) => eprintln!("Keeping legacy registration '{}': {error}", skill.path),
        }
    }
    Ok(migrated)
}

fn sort_skills(skills: &mut [SkillInfo]) {
    skills.sort_by(|a, b| {
        b.is_symlink
            .cmp(&a.is_symlink)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.agent.cmp(&b.agent))
            .then_with(|| a.path.cmp(&b.path))
    });
}

fn build_skill_info(
    cache: &mut MetadataCache,
    skill_path: &Path,
    name: String,
    agent: &str,
    is_symlink: bool,
    category: Option<String>,
) -> SkillInfo {
    let canonical = fs::canonicalize(skill_path).unwrap_or_else(|_| skill_path.to_path_buf());
    let canonical_path = canonical.to_string_lossy().into_owned();
    let managed_by_magpie = if is_symlink {
        managed_registration(skill_path, &canonical)
    } else {
        magpie_library_path(skill_path) || magpie_library_path(&canonical)
    };
    let (metadata, category_assignment) = cache.entry(canonical).or_insert_with(|| {
        (
            read_skill_metadata(skill_path),
            read_skill_gate_metadata(skill_path).category_assignment,
        )
    });

    SkillInfo {
        name: metadata.name.clone().unwrap_or(name),
        description: metadata
            .description
            .clone()
            .unwrap_or_else(|| String::from("No description")),
        path: skill_path.to_string_lossy().to_string(),
        canonical_path,
        agent: agent.to_string(),
        is_symlink,
        managed_by_magpie,
        category,
        category_assignment_mode: category_assignment
            .as_ref()
            .and_then(|assignment| assignment.mode.clone()),
        category_confidence: category_assignment
            .as_ref()
            .and_then(|assignment| assignment.confidence),
        category_classified_at: category_assignment
            .as_ref()
            .and_then(|assignment| assignment.classified_at.clone()),
        version: metadata.version.clone(),
        source: metadata.source.clone(),
    }
}

/// Scan a single agent's skills directory (flat)
fn scan_flat(config: &AgentConfig, cache: &mut MetadataCache) -> Vec<SkillInfo> {
    let mut skills = Vec::new();
    if !config.skills_path.exists() {
        return skills;
    }
    let entries = match fs::read_dir(&config.skills_path) {
        Ok(e) => e,
        Err(_) => return skills,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if scanner_artifact(&path) || !has_instructions(&path) {
            continue;
        }
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let is_symlink = entry.file_type().map(|ft| ft.is_symlink()).unwrap_or(false);
        skills.push(build_skill_info(
            cache,
            &path,
            name,
            config.name,
            is_symlink,
            None,
        ));
    }
    skills
}

/// Scan recursively — supports category folders (one level deep)
/// e.g. SharedSkills/security/007/SKILL.md → category="security"
fn scan_recursive(config: &AgentConfig, cache: &mut MetadataCache) -> Vec<SkillInfo> {
    let mut skills = Vec::new();
    if !config.skills_path.exists() {
        return skills;
    }
    let entries = match fs::read_dir(&config.skills_path) {
        Ok(e) => e,
        Err(_) => return skills,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if scanner_artifact(&path) || !path.is_dir() {
            continue;
        }
        let dir_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let is_symlink = entry.file_type().map(|ft| ft.is_symlink()).unwrap_or(false);

        // Check if this is a skill (has SKILL.md) or a category folder
        if has_instructions(&path) {
            // Direct skill at root level (no category)
            skills.push(build_skill_info(
                cache,
                &path,
                dir_name,
                config.name,
                is_symlink,
                None,
            ));
        } else if !is_symlink {
            // Only a real directory can be a category. Following an
            // external collection would treat its contents as local skills.
            let category_name = dir_name;
            if let Ok(sub_entries) = fs::read_dir(&path) {
                for sub_entry in sub_entries.flatten() {
                    let sub_path = sub_entry.path();
                    if scanner_artifact(&sub_path) || !has_instructions(&sub_path) {
                        continue;
                    }
                    let sub_name = sub_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    let sub_symlink = sub_entry
                        .file_type()
                        .map(|ft| ft.is_symlink())
                        .unwrap_or(false);
                    skills.push(build_skill_info(
                        cache,
                        &sub_path,
                        sub_name,
                        config.name,
                        sub_symlink,
                        Some(category_name.clone()),
                    ));
                }
            }
        }
    }
    skills
}

fn scan_all_skills_raw() -> Result<Vec<SkillInfo>, String> {
    let settings = settings::load_settings()?;
    Ok(scan_configured_skills(
        &get_agent_configs(&settings),
        Path::new(&settings.bin_path),
    ))
}

fn scan_configured_skills(configs: &[AgentConfig], bin_root: &Path) -> Vec<SkillInfo> {
    let mut cache = MetadataCache::new();
    let mut all_skills = Vec::new();
    for config in configs {
        if config.recursive {
            all_skills.extend(scan_recursive(config, &mut cache));
        } else {
            all_skills.extend(scan_flat(config, &mut cache));
        }
    }
    // A custom Bin may be a child of a scanned library. Its contents must
    // never appear as active shared entries or be linked back to agents.
    let canonical_bin = fs::canonicalize(bin_root).unwrap_or_else(|_| bin_root.to_path_buf());
    all_skills.retain(|row| {
        !Path::new(&row.path).starts_with(bin_root)
            && !Path::new(&row.canonical_path).starts_with(&canonical_bin)
    });
    let bin_config = AgentConfig::new(BIN_AGENT_NAME, bin_root.to_path_buf(), false);
    all_skills.extend(scan_flat(&bin_config, &mut cache));
    sort_skills(&mut all_skills);
    all_skills
}

fn repair_shared_library_links(
    skills: &[SkillInfo],
    configs: &[AgentConfig],
    detached: &DetachedLinks,
) -> Result<usize, String> {
    let mut repaired = 0;
    for entry in skills
        .iter()
        .filter(|s| s.agent == "Shared Library" && !s.is_symlink)
    {
        let path = Path::new(&entry.path);
        if !path.exists() || path.is_symlink() {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        repaired += sync_to_configured_agents(
            configs,
            detached,
            path,
            &name,
            None,
            LocalConflictStrategy::BackupAndReplace,
        )?
        .linked;
    }
    Ok(repaired)
}

/// Use one consistent inventory for a steady-state refresh. A repair can change
/// canonical targets or create agent rows, so never return a pre-repair snapshot.
pub fn scan_all_skills() -> Result<Vec<SkillInfo>, String> {
    let settings = settings::load_settings()?;
    let configs = get_agent_configs(&settings);
    Ok(scan_and_repair(&configs, Path::new(&settings.bin_path)))
}

fn scan_and_repair(configs: &[AgentConfig], bin_root: &Path) -> Vec<SkillInfo> {
    let mut skills = scan_configured_skills(configs, bin_root);
    let detached = match DetachedLinks::load() {
        Ok(choices) => choices,
        Err(error) => {
            eprintln!("Skipping automatic link repair: {error}");
            return skills;
        }
    };
    let Some(shared) = configs
        .iter()
        .find(|config| config.name == "Shared Library")
    else {
        return skills;
    };
    let root = &shared.skills_path;
    if shared.managed {
        return skills;
    }
    match repair_shared_library_sources_from_agent_symlinks(&skills, root) {
        Ok(0) => {}
        Ok(_) => skills = scan_configured_skills(configs, bin_root),
        Err(error) => {
            eprintln!("failed to repair shared library sources: {}", error);
            return scan_configured_skills(configs, bin_root);
        }
    }
    let migrated = match normalize_legacy_agent_symlinks(&skills, root) {
        Ok(count) => count > 0,
        Err(error) => {
            eprintln!("failed to normalize legacy symlinked skills: {}", error);
            return scan_configured_skills(configs, bin_root);
        }
    };
    match repair_shared_library_links(&skills, configs, &detached) {
        Ok(0) if !migrated => skills,
        Ok(_) => scan_configured_skills(configs, bin_root),
        Err(error) => {
            eprintln!("failed to repair shared library links: {}", error);
            scan_configured_skills(configs, bin_root)
        }
    }
}

/// Get available agent targets for installation
pub fn get_agent_paths() -> Vec<AgentTarget> {
    let Ok(settings) = settings::load_settings() else {
        return Vec::new();
    };
    let mut targets = get_agent_configs(&settings)
        .into_iter()
        .map(|c| AgentTarget {
            name: c.name.to_string(),
            path: c.skills_path.to_string_lossy().to_string(),
            exists: c.skills_path.exists(),
        })
        .collect::<Vec<_>>();

    let bin_root = PathBuf::from(&settings.bin_path);
    targets.push(AgentTarget {
        name: BIN_AGENT_NAME.to_string(),
        path: bin_root.to_string_lossy().to_string(),
        exists: bin_root.exists(),
    });

    targets
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentTarget {
    pub name: String,
    pub path: String,
    pub exists: bool,
}

#[derive(Debug, Default)]
struct SharedSyncSummary {
    linked: usize,
    already_linked: usize,
    backed_up_conflicts: usize,
    skipped_conflicts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalConflictStrategy {
    Skip,
    BackupAndReplace,
}

fn get_shared_library_root() -> Result<PathBuf, String> {
    Ok(PathBuf::from(
        settings::load_settings()?.shared_library_path,
    ))
}

fn get_bin_root() -> Result<PathBuf, String> {
    Ok(PathBuf::from(settings::load_settings()?.bin_path))
}

fn is_path_in_shared_library(path: &Path, shared_root: &Path) -> bool {
    // Check using raw paths first (handles symlinks inside the shared library
    // that point to external locations — canonicalization would resolve through
    // the symlink, making the path appear outside the library).
    if path.starts_with(shared_root) {
        return true;
    }

    // Fall back to canonical comparison for cases where either side needs resolution
    let canonical_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let canonical_shared_root =
        fs::canonicalize(shared_root).unwrap_or_else(|_| shared_root.to_path_buf());

    canonical_path.starts_with(&canonical_shared_root)
}

fn format_shared_sync_message(skill_name: &str, sync: &SharedSyncSummary) -> String {
    let mut parts = vec![format!("linked {} agents", sync.linked)];

    if sync.already_linked > 0 {
        parts.push(format!("{} already linked", sync.already_linked));
    }

    if sync.backed_up_conflicts > 0 {
        parts.push(format!("backed up {} conflicts", sync.backed_up_conflicts));
    }

    if !sync.skipped_conflicts.is_empty() {
        parts.push(format!(
            "skipped conflicts in {}",
            sync.skipped_conflicts.join(", ")
        ));
    }

    format!("Shared '{}' and {}", skill_name, parts.join(", "))
}

fn create_shared_skill_link(
    shared_skill_path: &Path,
    target_config: &AgentConfig,
    skill_name: &str,
) -> Result<(), String> {
    if !target_config.skills_path.exists() {
        fs::create_dir_all(&target_config.skills_path)
            .map_err(|e| format!("Failed to create target dir: {}", e))?;
    }

    let dest = target_config.skills_path.join(skill_name);
    create_directory_symlink(shared_skill_path, &dest)
}

fn local_conflict_backup_path(dest: &Path) -> Result<PathBuf, String> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let skill_name = dest.file_name().unwrap_or_default().to_string_lossy();

    for attempt in 0..1000 {
        let candidate = parent.join(format!(
            "{}.skill-gate-local-backup-{}",
            skill_name, attempt
        ));
        match transfer::vacant(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }

    Err(format!("No free backup name for '{}'", dest.display()))
}

fn merge_shared_sync_summary(summary: &mut SharedSyncSummary, next: SharedSyncSummary) {
    summary.linked += next.linked;
    summary.already_linked += next.already_linked;
    summary.backed_up_conflicts += next.backed_up_conflicts;
    summary.skipped_conflicts.extend(next.skipped_conflicts);
}

fn sync_shared_skill_to_agents(
    shared_skill_path: &Path,
    skill_name: &str,
    only_target: Option<&str>,
    local_conflict_strategy: LocalConflictStrategy,
) -> Result<SharedSyncSummary, String> {
    sync_to_configured_agents(
        &get_agent_configs(&settings::load_settings()?),
        &DetachedLinks::load()?,
        shared_skill_path,
        skill_name,
        only_target,
        local_conflict_strategy,
    )
}

fn sync_to_configured_agents(
    configs: &[AgentConfig],
    detached: &DetachedLinks,
    shared_skill_path: &Path,
    skill_name: &str,
    only_target: Option<&str>,
    local_conflict_strategy: LocalConflictStrategy,
) -> Result<SharedSyncSummary, String> {
    let shared_canonical = fs::canonicalize(shared_skill_path).map_err(|err| {
        format!(
            "Cannot resolve shared skill '{}': {err}",
            shared_skill_path.display()
        )
    })?;
    require_current_skill(shared_skill_path)?;
    let mut summary = SharedSyncSummary::default();
    let root = configs
        .iter()
        .find(|config| config.name == "Shared Library")
        .ok_or("Shared Library is not configured")?;
    if magpie_library_path(&shared_canonical) || magpie_library_path(shared_skill_path) {
        summary.skipped_conflicts.push("Magpie Library".to_string());
        return Ok(summary);
    }

    for target in configs
        .iter()
        .filter(|config| config.name != "Shared Library")
        .filter(|config| only_target.is_none_or(|name| config.name == name))
    {
        let dest = target.skills_path.join(skill_name);
        let removed = detached.contains(&dest, &root.skills_path);
        if removed && only_target.is_none() {
            continue;
        }
        if target.managed {
            summary.skipped_conflicts.push(target.name.to_string());
            continue;
        }

        if dest.is_symlink() {
            let target_path = fs::canonicalize(&dest).unwrap_or_else(|_| dest.clone());
            if target_path == shared_canonical {
                summary.already_linked += 1;
                continue;
            }
            // A category move can leave an old link to this Shared
            // Library. A broken link elsewhere may point to an offline
            // volume. Leave it and unrelated entries in place.
            let known_shared = if target_path == dest {
                fs::read_link(&dest).is_ok_and(|old| {
                    old.starts_with(&root.skills_path)
                        && !old
                            .components()
                            .any(|c| c == std::path::Component::ParentDir)
                })
            } else {
                is_path_in_shared_library(&target_path, &root.skills_path)
                    && has_instructions(&target_path)
            };
            if managed_registration(&dest, &target_path) || !known_shared {
                summary.skipped_conflicts.push(target.name.to_string());
                continue;
            }
            replace_entry(&dest, None, |ready| {
                create_directory_symlink(shared_skill_path, ready)
            })?;
            summary.linked += 1;
            continue;
        }

        if dest.exists() {
            if !has_instructions(&dest) {
                summary.skipped_conflicts.push(target.name.to_string());
                continue;
            }
            match local_conflict_strategy {
                LocalConflictStrategy::Skip => {
                    summary.skipped_conflicts.push(target.name.to_string());
                    continue;
                }
                LocalConflictStrategy::BackupAndReplace => {
                    let backup = local_conflict_backup_path(&dest)?;
                    replace_entry(&dest, Some(&backup), |ready| {
                        create_directory_symlink(shared_skill_path, ready)
                    })?;
                    summary.linked += 1;
                    summary.backed_up_conflicts += 1;
                    continue;
                }
            }
        }

        if removed {
            DetachedLinks::restore(&dest, || {
                create_shared_skill_link(shared_skill_path, target, skill_name)
            })?;
        } else {
            create_shared_skill_link(shared_skill_path, target, skill_name)?;
        }
        summary.linked += 1;
    }

    Ok(summary)
}

fn infer_skill_category(source_path: &str) -> Option<String> {
    scan_all_skills_raw()
        .ok()?
        .into_iter()
        .find(|skill| skill.path == source_path)
        .and_then(|skill| skill.category)
}

fn resolve_shared_library_install_category(
    source_path: &str,
    source: &Path,
    settings: &settings::AppSettings,
) -> (String, Option<f64>, Option<String>, Option<String>) {
    if settings.categorization_enabled {
        if let Ok(classification) = categorizer::categorize_skill_directory(source, settings) {
            return (
                classification.category_slug,
                classification.confidence,
                classification.reason,
                Some(settings.categorization_model.clone()),
            );
        }
    }

    (
        infer_skill_category(source_path).unwrap_or_else(|| String::from("uncategorized")),
        None,
        None,
        None,
    )
}

fn resolve_shared_category_from_path(skill_path: &Path, shared_root: &Path) -> String {
    let canonical_path = fs::canonicalize(skill_path).unwrap_or_else(|_| skill_path.to_path_buf());
    let relative = canonical_path
        .strip_prefix(shared_root)
        .ok()
        .and_then(|path| path.components().next());

    match relative {
        Some(std::path::Component::Normal(value)) => {
            let slug = value.to_string_lossy().to_string();
            if is_valid_shared_library_category_slug(&slug) {
                slug
            } else {
                String::from("uncategorized")
            }
        }
        _ => String::from("uncategorized"),
    }
}

fn ensure_skill_in_shared_library(
    source_path: &Path,
    skill_name: &str,
    category: Option<&str>,
) -> Result<PathBuf, String> {
    require_unmanaged(source_path)?;
    editable_metadata(source_path)?;
    let shared_root = get_shared_library_root()?;
    let canonical_source = fs::canonicalize(source_path).map_err(|e| {
        format!(
            "Failed to resolve source path '{}': {}",
            source_path.display(),
            e
        )
    })?;

    if is_path_in_shared_library(&canonical_source, &shared_root) {
        return Ok(canonical_source);
    }

    let target_dir = match category {
        Some(category_name) => shared_root.join(category_name),
        None => shared_root.clone(),
    };

    require_unmanaged(&target_dir)?;
    fs::create_dir_all(&target_dir)
        .map_err(|e| format!("Failed to create shared library directory: {}", e))?;

    let dest_path = target_dir.join(skill_name);
    if dest_path.exists() || dest_path.is_symlink() {
        return Err(format!(
            "Skill '{}' already exists in Shared Library",
            skill_name
        ));
    }

    transfer::share_directory(&canonical_source, &dest_path, |ready| {
        create_directory_symlink(&dest_path, ready)
    })?;
    Ok(dest_path)
}

fn remove_empty_shared_parent_dir(shared_skill_path: &Path, shared_root: &Path) {
    let Some(parent) = shared_skill_path.parent() else {
        return;
    };

    if parent == shared_root {
        return;
    }

    let is_empty = fs::read_dir(parent)
        .ok()
        .and_then(|mut entries| entries.next().map(|_| false))
        .unwrap_or(true);

    if is_empty {
        let _ = fs::remove_dir(parent);
    }
}

fn move_shared_skill_to_agent_local(
    shared_skill_path: &Path,
    target_agent: &str,
) -> Result<String, String> {
    let configs = get_agent_configs(&settings::load_settings()?);
    let target = configs
        .iter()
        .find(|config| config.name == target_agent)
        .ok_or_else(|| format!("Unknown agent: {}", target_agent))?;

    if target.name == "Shared Library" {
        return Err(String::from("Target agent must not be Shared Library"));
    }

    let shared_root = get_shared_library_root()?;

    // Check if the RAW path (before symlink resolution) is inside the shared library.
    // This is important when the shared library contains symlinks pointing to external
    // locations — fs::canonicalize would resolve through the symlink, making the
    // canonical path appear outside the shared library.
    let raw_abs = if shared_skill_path.is_absolute() {
        shared_skill_path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Failed to resolve current directory: {}", e))?
            .join(shared_skill_path)
    };
    if !is_path_in_shared_library(&raw_abs, &shared_root) {
        return Err(format!(
            "Skill '{}' is not stored in Shared Library",
            shared_skill_path.display()
        ));
    }

    let skill_name = shared_skill_path
        .file_name()
        .ok_or("Invalid shared skill path")?
        .to_string_lossy()
        .to_string();

    require_unmanaged(shared_skill_path)?;
    require_unmanaged(&target.skills_path)?;
    let resolved_source = fs::canonicalize(shared_skill_path)
        .map_err(|err| format!("Cannot resolve shared skill: {err}"))?;
    if !resolved_source.is_dir() {
        return Err("The shared skill must be a directory".to_string());
    }
    let dest_path = target.skills_path.join(&skill_name);
    let other_links = linked_agent_symlinks(&resolved_source, &dest_path)?;
    let target_is_link = dest_path.is_symlink();
    if target_is_link {
        require_unmanaged(&dest_path)?;
        if fs::canonicalize(&dest_path).as_ref().ok() != Some(&resolved_source) {
            return Err(format!(
                "Skill '{skill_name}' already exists in {target_agent}"
            ));
        }
    } else {
        transfer::vacant(&dest_path).map_err(|err| err.to_string())?;
    }
    fs::create_dir_all(&target.skills_path)
        .map_err(|err| format!("Failed to create target directory: {err}"))?;

    if shared_skill_path.is_symlink() {
        // Detach the registration, not the external source. Keep both links
        // valid until the complete copy is ready, even for a large tree.
        let expected = fs::read_link(shared_skill_path).map_err(|err| err.to_string())?;
        let copy = |dest: &Path| {
            copy_dir_recursive(&resolved_source, dest)
                .map_err(|err| format!("Cannot copy shared skill to {target_agent}: {err}"))
        };
        if target_is_link {
            replace_entry(&dest_path, None, copy)?;
        } else {
            copy(&dest_path)?;
        }
        transfer::remove_link(shared_skill_path, &expected)?;
    } else if target_is_link {
        transfer::detach_directory(shared_skill_path, &dest_path)?;
    } else {
        transfer::move_directory(shared_skill_path, &dest_path)?;
    }
    remove_unchanged_links(other_links)?;
    remove_empty_shared_parent_dir(shared_skill_path, &shared_root);

    Ok(format!(
        "Moved '{}' from Shared Library to {} as local",
        skill_name, target_agent
    ))
}

/// Install a skill to a target agent using the shared-library policy.
pub fn install_skill(source_path: &str, target_agent: &str) -> Result<String, String> {
    let configs = get_agent_configs(&settings::load_settings()?);
    let target = configs
        .iter()
        .find(|c| c.name == target_agent)
        .ok_or_else(|| format!("Unknown agent: {}", target_agent))?;

    let source = Path::new(source_path);
    require_unmanaged(source)?;
    require_unmanaged(&target.skills_path)?;
    require_current_skill(source)?;
    let skill_name = source
        .file_name()
        .ok_or("Invalid source path")?
        .to_string_lossy()
        .to_string();

    if target.name == "Shared Library" {
        let app_settings = settings::load_settings()?;
        let (category, confidence, reason, model) =
            resolve_shared_library_install_category(source_path, source, &app_settings);
        let shared_skill_path =
            ensure_skill_in_shared_library(source, &skill_name, Some(&category))?;
        write_category_assignment(
            &shared_skill_path,
            CategoryAssignmentMode::Auto,
            &category,
            confidence,
            reason,
            model,
        )?;
        let sync = sync_shared_skill_to_agents(
            &shared_skill_path,
            &skill_name,
            None,
            LocalConflictStrategy::Skip,
        )?;
        return Ok(format_shared_sync_message(&skill_name, &sync));
    }

    if !target.skills_path.exists() {
        fs::create_dir_all(&target.skills_path)
            .map_err(|e| format!("Failed to create target dir: {}", e))?;
    }

    let dest = target.skills_path.join(&skill_name);
    if dest.exists() || dest.is_symlink() {
        return Err(format!(
            "Skill '{}' already exists in {}",
            skill_name, target_agent
        ));
    }

    let resolved_source = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    let shared_root = get_shared_library_root()?;

    if is_path_in_shared_library(&resolved_source, &shared_root) {
        let sync = sync_shared_skill_to_agents(
            &resolved_source,
            &skill_name,
            Some(target_agent),
            LocalConflictStrategy::Skip,
        )?;
        if !sync.skipped_conflicts.is_empty() {
            return Err(format!(
                "Skill '{}' conflicts with existing content in {}",
                skill_name, target_agent
            ));
        }
        if sync.linked == 0 {
            return Err(format!(
                "Skill '{}' is already linked in {}",
                skill_name, target_agent
            ));
        }
        return Ok(format!("Linked '{}' to {}", skill_name, target_agent));
    }

    copy_dir_recursive(&resolved_source, &dest).map_err(|e| format!("Failed to copy: {}", e))?;

    Ok(format!("Copied '{}' to {}", skill_name, target_agent))
}

pub fn move_shared_skill_to_category(
    skill_path: &str,
    category_slug: &str,
) -> Result<String, String> {
    move_shared_skill_to_category_with_assignment(
        skill_path,
        category_slug,
        CategoryAssignmentMode::Manual,
        None,
        None,
        None,
    )
}

fn move_shared_skill_to_category_with_assignment(
    skill_path: &str,
    category_slug: &str,
    mode: CategoryAssignmentMode,
    confidence: Option<f64>,
    reason: Option<String>,
    model: Option<String>,
) -> Result<String, String> {
    if !is_valid_shared_library_category_slug(category_slug) {
        return Err(format!(
            "Unknown shared library category: {}",
            category_slug
        ));
    }

    let shared_root = get_shared_library_root()?;
    let current_path = Path::new(skill_path);
    require_unmanaged(current_path)?;
    require_current_skill(current_path)?;
    let canonical_current_path = fs::canonicalize(current_path).map_err(|error| {
        format!(
            "Failed to resolve shared skill '{}': {}",
            current_path.display(),
            error
        )
    })?;

    if !is_path_in_shared_library(&canonical_current_path, &shared_root) {
        return Err(format!(
            "Skill '{}' is not stored in Shared Library",
            skill_path
        ));
    }

    editable_metadata(&canonical_current_path)?;
    let skill_name = canonical_current_path
        .file_name()
        .ok_or("Invalid shared skill path")?
        .to_string_lossy()
        .to_string();
    let target_dir = shared_root.join(category_slug);
    let dest_path = target_dir.join(&skill_name);

    require_unmanaged(&target_dir)?;
    fs::create_dir_all(&target_dir)
        .map_err(|error| format!("Failed to create shared category dir: {}", error))?;

    let final_path = if dest_path == canonical_current_path {
        canonical_current_path.clone()
    } else {
        if dest_path.exists() || dest_path.is_symlink() {
            return Err(format!(
                "Skill '{}' already exists in Shared Library category '{}'",
                skill_name, category_slug
            ));
        }

        transfer::move_directory(&canonical_current_path, &dest_path)?;
        remove_empty_shared_parent_dir(&canonical_current_path, &shared_root);
        dest_path
    };

    write_category_assignment(&final_path, mode, category_slug, confidence, reason, model)?;
    sync_shared_skill_to_agents(
        &final_path,
        &skill_name,
        None,
        LocalConflictStrategy::BackupAndReplace,
    )?;

    Ok(format!(
        "Moved '{}' to Shared Library/{}",
        skill_name, category_slug
    ))
}

pub fn install_skill_to_shared_category(
    source_path: &str,
    category_slug: &str,
) -> Result<String, String> {
    if !is_valid_shared_library_category_slug(category_slug) {
        return Err(format!(
            "Unknown shared library category: {}",
            category_slug
        ));
    }

    let source = Path::new(source_path);
    require_unmanaged(source)?;
    require_current_skill(source)?;
    let skill_name = source
        .file_name()
        .ok_or("Invalid source path")?
        .to_string_lossy()
        .to_string();
    let shared_root = get_shared_library_root()?;

    if is_path_in_bin(source)? {
        return restore_bin_skill_to_shared_category_with_assignment(
            source_path,
            category_slug,
            CategoryAssignmentMode::Manual,
            None,
            None,
            None,
        );
    }

    let canonical_source = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());

    if is_path_in_shared_library(&canonical_source, &shared_root) {
        return move_shared_skill_to_category(source_path, category_slug);
    }

    let shared_skill_path =
        ensure_skill_in_shared_library(source, &skill_name, Some(category_slug))?;
    write_category_assignment(
        &shared_skill_path,
        CategoryAssignmentMode::Manual,
        category_slug,
        None,
        None,
        None,
    )?;
    let sync = sync_shared_skill_to_agents(
        &shared_skill_path,
        &skill_name,
        None,
        LocalConflictStrategy::Skip,
    )?;

    Ok(format_shared_sync_message(&skill_name, &sync))
}

#[derive(Debug, Serialize)]
pub struct ClassificationReport {
    pub message: String,
    pub failed: usize,
}

pub fn auto_categorize_shared_skills(
    skill_paths: Vec<String>,
) -> Result<ClassificationReport, String> {
    let settings = settings::load_settings()?;
    categorizer::validate(&settings)?;

    let shared_root = get_shared_library_root()?;
    let mut recategorized = 0;
    let mut unchanged = 0;
    let mut skipped_manual = 0;
    let mut failed = 0;

    for skill_path in skill_paths {
        let skill_dir = PathBuf::from(&skill_path);
        let canonical_path = match fs::canonicalize(&skill_dir) {
            Ok(path) => path,
            Err(_) => {
                failed += 1;
                continue;
            }
        };

        if !is_path_in_shared_library(&canonical_path, &shared_root) || canonical_path.is_symlink()
        {
            failed += 1;
            continue;
        }

        if managed_location(&skill_dir)
            || require_current_skill(&skill_dir).is_err()
            || editable_metadata(&skill_dir).is_err()
        {
            failed += 1;
            continue;
        }

        let metadata = read_skill_gate_metadata(&canonical_path);
        if metadata
            .category_assignment
            .as_ref()
            .and_then(|assignment| assignment.mode.clone())
            == Some(CategoryAssignmentMode::Manual)
        {
            skipped_manual += 1;
            continue;
        }

        let classification =
            match categorizer::categorize_skill_directory(&canonical_path, &settings) {
                Ok(result) => result,
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };

        let target_slug = classification.category_slug;
        let current_slug = resolve_shared_category_from_path(&canonical_path, &shared_root);

        if current_slug == target_slug {
            if write_category_assignment(
                &canonical_path,
                CategoryAssignmentMode::Auto,
                &target_slug,
                classification.confidence,
                classification.reason,
                Some(settings.categorization_model.clone()),
            )
            .is_err()
            {
                failed += 1;
                continue;
            }
            unchanged += 1;
            continue;
        }

        if move_shared_skill_to_category_with_assignment(
            canonical_path.to_string_lossy().as_ref(),
            &target_slug,
            CategoryAssignmentMode::Auto,
            classification.confidence,
            classification.reason,
            Some(settings.categorization_model.clone()),
        )
        .is_ok()
        {
            recategorized += 1;
        } else {
            failed += 1;
        }
    }

    Ok(ClassificationReport {
        message: format!(
            "Auto-categorized {recategorized} skills, {unchanged} unchanged, {skipped_manual} manual skipped, {failed} failed"
        ),
        failed,
    })
}

pub fn reconcile_shared_library_targets() -> Result<String, String> {
    let settings = settings::load_settings()?;
    let detached = DetachedLinks::load()?;
    let configs = get_agent_configs(&settings);
    let shared_skills = scan_configured_skills(&configs, Path::new(&settings.bin_path))
        .into_iter()
        .filter(|skill| skill.agent == "Shared Library")
        .map(|skill| {
            let path = PathBuf::from(skill.path);
            let skill_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            (path, skill_name)
        })
        .collect::<Vec<_>>();
    let mut summary = SharedSyncSummary::default();

    for (shared_skill_path, skill_name) in shared_skills {
        let next = sync_to_configured_agents(
            &configs,
            &detached,
            &shared_skill_path,
            &skill_name,
            None,
            LocalConflictStrategy::BackupAndReplace,
        )?;
        merge_shared_sync_summary(&mut summary, next);
    }

    let mut parts = vec![format!("linked {} agents", summary.linked)];
    if summary.already_linked > 0 {
        parts.push(format!("{} already linked", summary.already_linked));
    }
    if summary.backed_up_conflicts > 0 {
        parts.push(format!(
            "backed up {} conflicts",
            summary.backed_up_conflicts
        ));
    }
    if !summary.skipped_conflicts.is_empty() {
        parts.push(format!(
            "skipped conflicts in {}",
            summary.skipped_conflicts.join(", ")
        ));
    }

    Ok(format!(
        "Reconciled Shared Library and {}",
        parts.join(", ")
    ))
}

fn create_directory_symlink(target: &Path, link_path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link_path)
        .map_err(|e| format!("Failed to create symlink: {}", e))?;

    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(target, link_path)
        .map_err(|e| format!("Failed to create symlink: {}", e))?;

    Ok(())
}

fn unique_bin_skill_path(bin_root: &Path, skill_name: &str) -> Result<PathBuf, String> {
    for attempt in 0..1000 {
        let candidate = if attempt == 0 {
            bin_root.join(skill_name)
        } else {
            bin_root.join(format!("{skill_name}-{attempt}"))
        };
        match transfer::vacant(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    Err(format!("No free Bin name for '{skill_name}'"))
}

fn move_path_to_destination(source: &Path, dest: &Path) -> Result<(), String> {
    if source.is_symlink() {
        let target = fs::canonicalize(source).map_err(|error| {
            format!(
                "Failed to resolve symlink target '{}': {}",
                source.display(),
                error
            )
        })?;
        let expected = fs::read_link(source).map_err(|err| err.to_string())?;
        create_directory_symlink(&target, dest)?;
        if let Err(error) = transfer::remove_link(source, &expected) {
            let _ = transfer::remove_link(dest, &target);
            return Err(error);
        }
        return Ok(());
    }
    transfer::move_directory(source, dest)
}

fn is_path_inside_root(path: &Path, root: &Path) -> bool {
    let raw_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|current_dir| current_dir.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };

    if raw_path.starts_with(root) {
        return true;
    }

    let canonical_path = fs::canonicalize(path).unwrap_or_else(|_| raw_path.clone());
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    canonical_path.starts_with(canonical_root)
}

fn is_path_in_bin(path: &Path) -> Result<bool, String> {
    let bin_root = get_bin_root()?;
    Ok(is_path_inside_root(path, &bin_root))
}

fn restore_bin_skill_to_agent(source_path: &str, target_agent: &str) -> Result<String, String> {
    let source = Path::new(source_path);
    if !source.exists() && !source.is_symlink() {
        return Err(format!("Path does not exist: {}", source_path));
    }

    if !is_path_in_bin(source)? {
        return Err(format!("Skill '{}' is not stored in Bin", source_path));
    }

    let configs = get_agent_configs(&settings::load_settings()?);
    let target = configs
        .iter()
        .find(|config| config.name == target_agent)
        .ok_or_else(|| format!("Unknown agent: {}", target_agent))?;

    require_unmanaged(source)?;
    require_unmanaged(&target.skills_path)?;
    let detached = DetachedLinks::load()?;
    let skill_name = detached
        .original_name(source, &target.skills_path)
        .or_else(|| source.file_name())
        .ok_or("Invalid source path")?
        .to_string_lossy()
        .to_string();
    fs::create_dir_all(&target.skills_path)
        .map_err(|error| format!("Failed to create target dir: {}", error))?;
    let dest = target.skills_path.join(&skill_name);
    if dest.exists() || dest.is_symlink() {
        return Err(format!(
            "Skill '{}' already exists in {}",
            skill_name, target_agent
        ));
    }

    DetachedLinks::restore(&dest, || move_path_to_destination(source, &dest))?;

    Ok(format!("Restored '{}' to {}", skill_name, target_agent))
}

fn restore_bin_skill_to_shared_library(source_path: &str) -> Result<String, String> {
    let source = Path::new(source_path);
    require_unmanaged(source)?;
    let app_settings = settings::load_settings()?;
    let (category, confidence, reason, model) =
        resolve_shared_library_install_category(source_path, source, &app_settings);

    restore_bin_skill_to_shared_category_with_assignment(
        source_path,
        &category,
        CategoryAssignmentMode::Auto,
        confidence,
        reason,
        model,
    )
}

fn restore_bin_skill_to_shared_category_with_assignment(
    source_path: &str,
    category_slug: &str,
    mode: CategoryAssignmentMode,
    confidence: Option<f64>,
    reason: Option<String>,
    model: Option<String>,
) -> Result<String, String> {
    if !is_valid_shared_library_category_slug(category_slug) {
        return Err(format!(
            "Unknown shared library category: {}",
            category_slug
        ));
    }

    let source = Path::new(source_path);
    if !source.exists() && !source.is_symlink() {
        return Err(format!("Path does not exist: {}", source_path));
    }

    if !is_path_in_bin(source)? {
        return Err(format!("Skill '{}' is not stored in Bin", source_path));
    }

    let skill_name = source
        .file_name()
        .ok_or("Invalid source path")?
        .to_string_lossy()
        .to_string();
    let shared_root = get_shared_library_root()?;
    let target_dir = shared_root.join(category_slug);
    let dest = target_dir.join(&skill_name);

    require_unmanaged(source)?;
    require_unmanaged(&target_dir)?;
    editable_metadata(source)?;
    fs::create_dir_all(&target_dir)
        .map_err(|error| format!("Failed to create shared category dir: {}", error))?;

    let final_path = if source.is_symlink() {
        let canonical_source = fs::canonicalize(source).map_err(|error| {
            format!(
                "Failed to resolve Bin symlink '{}': {}",
                source.display(),
                error
            )
        })?;

        if is_path_in_shared_library(&canonical_source, &shared_root) {
            let result = move_shared_skill_to_category_with_assignment(
                canonical_source.to_string_lossy().as_ref(),
                category_slug,
                mode,
                confidence,
                reason,
                model,
            )?;
            fs::remove_file(source).map_err(|error| {
                format!(
                    "Failed to remove Bin symlink '{}': {}",
                    source.display(),
                    error
                )
            })?;
            return Ok(format!("Restored via Bin: {}", result));
        }

        if dest.exists() || dest.is_symlink() {
            return Err(format!(
                "Skill '{}' already exists in Shared Library category '{}'",
                skill_name, category_slug
            ));
        }

        copy_dir_recursive(&canonical_source, &dest)
            .map_err(|error| format!("Failed to copy Bin symlink target: {}", error))?;
        fs::remove_file(source).map_err(|error| {
            format!(
                "Failed to remove Bin symlink '{}': {}",
                source.display(),
                error
            )
        })?;
        dest
    } else {
        if dest.exists() || dest.is_symlink() {
            return Err(format!(
                "Skill '{}' already exists in Shared Library category '{}'",
                skill_name, category_slug
            ));
        }

        move_path_to_destination(source, &dest)?;
        dest
    };

    write_skill_gate_metadata(
        &final_path,
        &SkillGateMetadata {
            category_assignment: Some(CategoryAssignment {
                mode: Some(mode),
                slug: Some(category_slug.to_string()),
                confidence,
                classified_at: None,
                reason,
                model,
            }),
        },
    )?;
    let sync =
        sync_shared_skill_to_agents(&final_path, &skill_name, None, LocalConflictStrategy::Skip)?;

    Ok(format_shared_sync_message(&skill_name, &sync))
}

fn linked_agent_symlinks(
    canonical_path: &Path,
    source: &Path,
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let mut links = Vec::new();
    for skill in scan_all_skills_raw()?.into_iter().filter(|skill| {
        skill.agent != "Shared Library"
            && skill.agent != BIN_AGENT_NAME
            && skill.is_symlink
            && Path::new(&skill.canonical_path) == canonical_path
            && Path::new(&skill.path) != source
    }) {
        let path = PathBuf::from(&skill.path);
        if managed_registration(&path, canonical_path) || managed_location(&path) {
            continue;
        }
        let target = fs::read_link(&path)
            .map_err(|err| format!("Cannot inspect '{}': {err}", path.display()))?;
        links.push((path, target));
    }
    Ok(links)
}

fn remove_unchanged_links(links: Vec<(PathBuf, PathBuf)>) -> Result<usize, String> {
    let mut removed = 0;
    for (linked, expected) in links {
        if fs::read_link(&linked).is_ok_and(|target| target == expected) {
            transfer::remove_link(&linked, &expected)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Move a skill out of an agent into the app Bin.
pub fn move_skill_to_bin(skill_path: &str) -> Result<String, String> {
    let path = Path::new(skill_path);

    if !path.exists() && !path.is_symlink() {
        return Err(format!("Path does not exist: {}", skill_path));
    }

    require_unmanaged(path)?;
    require_current_skill(path)?;
    let skill_name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let app_settings = settings::load_settings()?;
    let bin_root = PathBuf::from(app_settings.bin_path);
    require_unmanaged(&bin_root)?;
    if path
        .parent()
        .is_some_and(|parent| is_path_inside_root(parent, &bin_root))
    {
        return Err("This skill is already in the Bin".to_string());
    }
    if !path.is_symlink() && is_path_inside_root(&bin_root, path) {
        return Err("The Bin cannot be inside the skill being moved".to_string());
    }
    fs::create_dir_all(&bin_root)
        .map_err(|error| format!("Failed to create Bin folder: {}", error))?;
    let dest = unique_bin_skill_path(&bin_root, &skill_name)?;

    let shared_root = PathBuf::from(app_settings.shared_library_path);
    let raw_abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("Failed to resolve current directory: {}", error))?
            .join(path)
    };
    // Check the entry's parent. Following an agent's final symlink would
    // mistake that one registration for the entire shared installation.
    let is_shared_source = raw_abs
        .parent()
        .is_some_and(|parent| is_path_in_shared_library(parent, &shared_root));
    let canonical_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let linked = if is_shared_source {
        linked_agent_symlinks(&canonical_path, path)?
    } else {
        Vec::new()
    };

    if !is_shared_source
        && path.is_symlink()
        && is_path_in_shared_library(&canonical_path, &shared_root)
    {
        DetachedLinks::remove(&raw_abs, &shared_root, &canonical_path, &dest, || {
            move_path_to_destination(path, &dest)
        })?;
    } else {
        move_path_to_destination(path, &dest)?;
    }
    let removed_links = remove_unchanged_links(linked)?;

    if is_shared_source {
        remove_empty_shared_parent_dir(path, &shared_root);
    }

    if removed_links > 0 {
        Ok(format!(
            "Moved '{}' to Bin and removed {} linked agent symlinks",
            skill_name, removed_links
        ))
    } else {
        Ok(format!("Moved '{}' to Bin", skill_name))
    }
}

/// Uninstall (remove) a skill from an agent
pub fn uninstall_skill(skill_path: &str) -> Result<String, String> {
    settings::load_settings()?;
    let path = Path::new(skill_path);

    if !path.exists() && !path.is_symlink() {
        return Err(format!("Path does not exist: {}", skill_path));
    }

    require_unmanaged(path)?;
    require_current_skill(path)?;
    let skill_name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    if path.is_symlink() {
        // Safe: just remove the symlink, not the target
        let expected = fs::read_link(path).map_err(|err| err.to_string())?;
        transfer::remove_link(path, &expected)?;
        Ok(format!("Removed symlink '{}'", skill_name))
    } else {
        let shared_root = get_shared_library_root()?;
        let canonical_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let linked = if !is_path_in_bin(path)? && is_path_in_shared_library(path, &shared_root) {
            linked_agent_symlinks(&canonical_path, path)?
        } else {
            Vec::new()
        };
        fs::remove_dir_all(path).map_err(|e| format!("Failed to remove directory: {e}"))?;
        let removed = remove_unchanged_links(linked)?;
        if removed == 0 {
            Ok(format!("Removed '{skill_name}' and all contents"))
        } else {
            Ok(format!(
                "Removed '{skill_name}' and {removed} linked agent symlinks"
            ))
        }
    }
}

#[derive(Debug, Serialize)]
pub struct MigrationFailure {
    path: String,
    name: String,
    error: String,
}

#[derive(Default, Debug, Serialize)]
pub struct MigrationReport {
    succeeded: Vec<String>,
    failures: Vec<MigrationFailure>,
}

/// Report each original row by path. Two different installations can have
/// the same display name, so a human-readable count alone is insufficient.
pub fn batch_migrate_skills(
    skills: Vec<SkillInfo>,
    target_agent: &str,
    check: impl Fn(&SkillInfo) -> Result<(), String>,
) -> Result<MigrationReport, String> {
    settings::load_settings()?;
    let mut report = MigrationReport::default();

    for skill in skills {
        let source_path = Path::new(&skill.path);
        let result = if !source_path.exists() && !source_path.is_symlink() {
            Err("Skill not found".to_string())
        } else if let Err(error) = check(&skill).and_then(|_| require_current_skill(source_path)) {
            Err(error)
        } else if skill.agent == BIN_AGENT_NAME {
            if target_agent == "Shared Library" {
                restore_bin_skill_to_shared_library(&skill.path)
            } else {
                restore_bin_skill_to_agent(&skill.path, target_agent)
            }
        } else if skill.agent == "Shared Library" && target_agent != "Shared Library" {
            move_shared_skill_to_agent_local(source_path, target_agent)
        } else {
            install_skill(&skill.path, target_agent)
        };

        match result {
            Ok(_) => report.succeeded.push(skill.path),
            Err(error) => report.failures.push(MigrationFailure {
                path: skill.path,
                name: skill.name,
                error,
            }),
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{self, AppSettings};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn with_temp_home<T>(test: impl FnOnce(&Path) -> T) -> T {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let temp_home = std::env::temp_dir().join(format!(
            "skill-gate-test-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&temp_home).unwrap();
        let previous = settings::test_home(Some(temp_home.clone()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&temp_home)));
        settings::test_home(previous);
        let _ = fs::remove_dir_all(&temp_home);

        match result {
            Ok(value) => value,
            Err(err) => std::panic::resume_unwind(err),
        }
    }

    #[test]
    fn parallel_fixtures_have_independent_config_and_agent_roots() {
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    barrier.wait();
                    with_temp_home(|home| {
                        assert!(settings::settings_path().unwrap().starts_with(home));
                        assert!(get_agent_configs(&settings::load_settings().unwrap())
                            .iter()
                            .all(|target| target.skills_path.starts_with(home)));
                        let path = home.join("SharedSkills/overlap");
                        create_skill(&path);
                        assert_eq!(scan_all_skills().unwrap().len(), 5);
                        assert!(home.join(".codex/skills/overlap").is_symlink());
                    })
                });
            }
        });
    }

    // Pure scanner tests supply trusted synthetic rows. The command test
    // exercises inventory checks through the real IPC boundary.
    fn batch_migrate_skills(
        skills: Vec<SkillInfo>,
        agent: &str,
    ) -> Result<MigrationReport, String> {
        super::batch_migrate_skills(skills, agent, |_| Ok(()))
    }

    fn create_skill(path: &Path) {
        fs::create_dir_all(path).unwrap();
        fs::write(
            path.join("SKILL.md"),
            "---\ndescription: test skill\n---\nbody",
        )
        .unwrap();
    }

    fn symlink_dir(src: &Path, dst: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(src, dst).unwrap();

        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(src, dst).unwrap();
    }

    fn test_skill(name: &str, path: &str, is_symlink: bool) -> SkillInfo {
        SkillInfo {
            name: String::from(name),
            description: String::new(),
            path: String::from(path),
            canonical_path: String::from(path),
            agent: String::from("Codex"),
            is_symlink,
            managed_by_magpie: false,
            category: None,
            category_assignment_mode: None,
            category_confidence: None,
            category_classified_at: None,
            version: None,
            source: None,
        }
    }

    #[test]
    fn previews_use_only_visible_regular_files_in_the_scanned_source() {
        with_temp_home(|home| {
            let source = home.join("source");
            create_skill(&source);
            let root = fs::canonicalize(&source).unwrap();
            let registration = home.join("registered-alias");
            symlink_dir(&source, &registration);
            let read = |file: &str| crate::preview::read(&registration, &root, Path::new(file));

            fs::create_dir_all(source.join("文件")).unwrap();
            fs::write(source.join("文件/demo.HTML"), "文字 <h1>Title</h1>").unwrap();
            assert_eq!(
                read("文件/demo.HTML").unwrap(),
                "文字 <h1>Title</h1>".as_bytes()
            );
            fs::write(source.join("test.png"), [0, 128, 255]).unwrap();
            assert_eq!(read("test.png").unwrap(), [0, 128, 255]);
            fs::write(source.join("other.bin"), [1, 2]).unwrap();
            fs::write(source.join(".state.json"), "{}").unwrap();
            fs::write(home.join("outside.txt"), "unrelated").unwrap();
            symlink_dir(home, &source.join("nested-link"));
            for path in [
                "other.bin",
                ".state.json",
                "../outside.txt",
                "nested-link/outside.txt",
                "absent.png",
            ] {
                assert!(read(path).is_err(), "{path}");
            }
            assert!(read(source.join("test.png").to_str().unwrap()).is_err());
            fs::File::create(source.join("large.md"))
                .unwrap()
                .set_len(512 * 1024 + 1)
                .unwrap();
            fs::File::create(source.join("large.pdf"))
                .unwrap()
                .set_len(8 * 1024 * 1024 + 1)
                .unwrap();
            assert!(read("large.md").unwrap_err().contains("Too large"));
            assert!(read("large.pdf").unwrap_err().contains("Too large"));
            let other = home.join("other-skill");
            create_skill(&other);
            fs::write(other.join("test.png"), [5]).unwrap();
            fs::rename(&registration, home.join("old-link")).unwrap();
            symlink_dir(&other, &registration);
            assert!(read("test.png").is_err());
        });
    }

    #[test]
    fn preview_command_returns_raw_bytes_only_after_scan_and_expires_on_rescan() {
        use crate::Library;
        use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponseBody};
        use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets};
        use tauri::webview::InvokeRequest;
        with_temp_home(|home| {
            let skill = home.join(".codex/skills/example");
            create_skill(&skill);
            let payload = [0, 1, 128, 255];
            fs::write(skill.join("image.png"), payload).unwrap();
            for dir in [".git", "node_modules", "refs/__pycache__", "refs/文件"] {
                fs::create_dir_all(skill.join(dir)).unwrap();
                fs::write(skill.join(dir).join("notes.txt"), "fixture").unwrap();
            }
            fs::write(skill.join(".env"), "private").unwrap();
            let unrelated = home.join("unrelated");
            create_skill(&unrelated);
            symlink_dir(&unrelated, &skill.join("ref-link"));

            let app = mock_builder()
                .manage(Library::default())
                .invoke_handler(tauri::generate_handler![
                    crate::scan_skills,
                    crate::read_skill_preview,
                    crate::read_skill_content,
                    crate::list_skill_files,
                    crate::move_skill_to_bin,
                    crate::uninstall_skill,
                    crate::batch_migrate_skills
                ])
                .build(mock_context(noop_assets()))
                .unwrap();
            let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
                .build()
                .unwrap();
            let invoke = |name: &str, data| {
                get_ipc_response(
                    &window,
                    InvokeRequest {
                        cmd: name.to_string(),
                        callback: CallbackFn(0),
                        error: CallbackFn(1),
                        body: InvokeBody::Json(data),
                        url: if cfg!(any(windows, target_os = "android")) {
                            "http://tauri.localhost"
                        } else {
                            "tauri://localhost"
                        }
                        .parse()
                        .unwrap(),
                        headers: Default::default(),
                        invoke_key: tauri::test::INVOKE_KEY.to_string(),
                    },
                )
            };
            let preview = || {
                invoke(
                    "read_skill_preview",
                    serde_json::json!({
                        "skillPath": skill, "relativePath":"image.png",
                    }),
                )
            };
            assert!(preview().is_err());
            let detail = |cmd: &str| invoke(cmd, serde_json::json!({"skillPath": skill}));
            for cmd in ["read_skill_content", "list_skill_files"] {
                assert!(detail(cmd).is_err(), "unscanned {cmd}");
            }
            invoke("scan_skills", serde_json::json!({})).unwrap();
            for cmd in ["read_skill_content", "list_skill_files"] {
                assert!(invoke(cmd, serde_json::json!({"skillPath": unrelated})).is_err());
            }
            let content: String = detail("read_skill_content").unwrap().deserialize().unwrap();
            assert!(content.contains("test skill"));
            let files: Vec<String> = detail("list_skill_files").unwrap().deserialize().unwrap();
            assert_eq!(
                files,
                ["📄 SKILL.md", "📄 image.png", "📄 refs/文件/notes.txt"]
            );
            let large = fs::File::create(skill.join("SKILL.md")).unwrap();
            large.set_len(2 * 1024 * 1024 + 1).unwrap();
            drop(large);
            assert!(detail("read_skill_content")
                .unwrap_err()
                .to_string()
                .contains("Too large"));
            assert!(detail("list_skill_files").is_ok());
            fs::write(skill.join("SKILL.md"), &content).unwrap();
            let InvokeResponseBody::Raw(received) = preview().unwrap() else {
                panic!("A preview should use the binary channel");
            };
            assert_eq!(received, payload);
            let moved = home.join("retired");
            fs::rename(&skill, &moved).unwrap();
            invoke("scan_skills", serde_json::json!({})).unwrap();
            fs::rename(&moved, &skill).unwrap();
            assert!(preview().is_err());
            assert!(detail("read_skill_content").is_err());
            assert!(detail("list_skill_files").is_err());
            assert!(detail("move_skill_to_bin").is_err());
            invoke("scan_skills", serde_json::json!({})).unwrap();
            assert!(
                detail("uninstall_skill").is_err(),
                "only the Bin supports permanent removal"
            );
            assert!(invoke(
                "move_skill_to_bin",
                serde_json::json!({"skillPath": unrelated})
            )
            .is_err());
            assert!(unrelated.join("SKILL.md").is_file());
            let previous = home.join("previous");
            fs::rename(&skill, &previous).unwrap();
            create_skill(&skill);
            assert!(
                detail("move_skill_to_bin").is_err(),
                "the same name now points to a different folder"
            );
            assert!(skill.join("SKILL.md").exists());
            fs::rename(&skill, home.join("new-edition")).unwrap();
            fs::rename(&previous, &skill).unwrap();
            invoke("move_skill_to_bin", serde_json::json!({"skillPath": skill})).unwrap();
            assert!(!skill.exists());
            assert!(preview().is_err());
            let rows: Vec<SkillInfo> = invoke("scan_skills", serde_json::json!({}))
                .unwrap()
                .deserialize()
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].agent, "Bin");
            let bin_path = rows[0].path.clone();
            let mut unavailable = rows[0].clone();
            unavailable.path = unrelated.to_string_lossy().into_owned();
            let report: serde_json::Value = invoke(
                "batch_migrate_skills",
                serde_json::json!({
                    "skills": [unavailable, rows[0]], "targetAgent": "Codex"
                }),
            )
            .unwrap()
            .deserialize()
            .unwrap();
            assert_eq!(report["succeeded"], serde_json::json!([bin_path]));
            assert_eq!(report["failures"].as_array().unwrap().len(), 1);
            assert_eq!(report["failures"][0]["path"], serde_json::json!(unrelated));
            assert!(unrelated.join("SKILL.md").is_file());
            assert_eq!(fs::read(skill.join("image.png")).unwrap(), payload);
            invoke("scan_skills", serde_json::json!({})).unwrap();
            detail("move_skill_to_bin").unwrap();
            let rows: Vec<SkillInfo> = invoke("scan_skills", serde_json::json!({}))
                .unwrap()
                .deserialize()
                .unwrap();
            let bin = PathBuf::from(&rows[0].path);
            let delete = || invoke("uninstall_skill", serde_json::json!({"skillPath": bin}));
            fs::rename(&bin, home.join("old-bin")).unwrap();
            create_skill(&bin);
            assert!(delete().is_err());
            assert!(bin.join("SKILL.md").is_file());
            invoke("scan_skills", serde_json::json!({})).unwrap();
            let original_settings = settings::load_settings().unwrap();
            settings::save_settings(&AppSettings {
                bin_path: home.join("other-bin").to_string_lossy().into_owned(),
                ..original_settings.clone()
            })
            .unwrap();
            assert!(delete().is_err());
            assert!(bin.join("SKILL.md").is_file());
            settings::save_settings(&original_settings).unwrap();
            delete().unwrap();
            assert!(!bin.exists());
            assert!(home.join("old-bin/image.png").is_file());
        });
    }

    #[test]
    fn recovery_sharing_with_a_failed_link_leaves_the_real_directory_in_place() {
        with_temp_home(|home| {
            let source = home.join("original");
            let dest = home.join("shared");
            create_skill(&source);
            assert!(transfer::share_directory(&source, &dest, |_| Err("failure".into())).is_err());
            assert!(!source.is_symlink());
            assert!(source.join("SKILL.md").is_file());
            assert!(!dest.exists());
            assert_eq!(fs::read_dir(home).unwrap().count(), 1);
        });
    }

    #[test]
    fn recovery_changed_registration_survives_both_replacement_and_cleanup() {
        with_temp_home(|home| {
            let source = home.join("original");
            let next = home.join("next");
            let link = home.join("link");
            create_skill(&source);
            create_skill(&next);
            symlink_dir(&source, &link);
            let result = replace_entry(&link, None, |ready| {
                transfer::remove_link(&link, &source)?;
                create_directory_symlink(&next, &link)?;
                create_skill(ready);
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(
                remove_unchanged_links(vec![(link.clone(), source.clone())]).unwrap(),
                0
            );
            assert_eq!(fs::read_link(link).unwrap(), next);
            assert!(source.join("SKILL.md").exists());
            assert_eq!(fs::read_dir(home).unwrap().count(), 3);
        });
    }

    #[test]
    fn recovery_exhausted_names_do_not_use_unchecked_fallbacks() {
        with_temp_home(|home| {
            let direct = home.join("skill");
            fs::create_dir(&direct).unwrap();
            for i in 0..1000 {
                fs::create_dir(home.join(format!("skill.skill-gate-local-backup-{i}"))).unwrap();
                if i > 0 {
                    fs::create_dir(home.join(format!("skill-{i}"))).unwrap();
                }
            }
            assert!(local_conflict_backup_path(&direct).is_err());
            assert!(unique_bin_skill_path(home, "skill").is_err());
            assert_eq!(fs::read_dir(home).unwrap().count(), 2000);
        });
    }

    #[test]
    fn recovery_missing_external_source_does_not_replace_a_working_skill() {
        with_temp_home(|home| {
            let local = home.join("SharedSkills/example");
            create_skill(&local);
            let unavailable = home.join("offline/example");
            assert!(relink_shared_skill_to_external_source(&local, &unavailable).is_err());
            assert!(!local.is_symlink());
            assert!(local.join("SKILL.md").is_file());
        });
    }

    #[test]
    fn recovery_failed_detach_leaves_the_target_link_and_shared_link_in_place() {
        with_temp_home(|home| {
            let external = home.join("other/example");
            create_skill(&external);
            symlink_dir(&home.join("missing"), &external.join("offline"));
            let shared = home.join("SharedSkills/example");
            let agent = home.join(".codex/skills/example");
            for link in [&shared, &agent] {
                fs::create_dir_all(link.parent().unwrap()).unwrap();
            }
            symlink_dir(&external, &shared);
            symlink_dir(&shared, &agent);
            assert!(move_shared_skill_to_agent_local(&shared, "Codex").is_err());
            assert_eq!(fs::read_link(&agent).unwrap(), shared);
            assert_eq!(fs::read_link(&shared).unwrap(), external);
            assert!(agent.join("SKILL.md").is_file());
            assert_eq!(fs::read_dir(agent.parent().unwrap()).unwrap().count(), 1);
        });
    }

    #[test]
    fn recovery_detach_does_not_delete_bin_or_shared_aliases() {
        with_temp_home(|home| {
            let external = home.join("other/example");
            create_skill(&external);
            let shared = home.join("SharedSkills/example");
            let other = home.join("SharedSkills/alternative");
            let bin = get_bin_root().unwrap().join("example");
            let agent = home.join(".codex/skills/example");
            let old = home.join(".claude/skills/example");
            for link in [&shared, &other, &bin, &agent, &old] {
                fs::create_dir_all(link.parent().unwrap()).unwrap();
                symlink_dir(&external, link);
            }
            move_shared_skill_to_agent_local(&shared, "Codex").unwrap();
            for path in [&external, &agent] {
                assert!(!path.is_symlink());
                assert!(path.join("SKILL.md").is_file());
            }
            assert!(!old.is_symlink());
            assert!(!shared.is_symlink());
            assert_eq!(fs::read_link(&other).unwrap(), external);
            assert_eq!(fs::read_link(&bin).unwrap(), external);
        });
    }

    #[test]
    fn recovery_managed_registrations_cannot_be_moved_removed_or_shared() {
        with_temp_home(|home| {
            let library = home.join(".config/magpie/library/skills");
            let real = library.join("managed");
            let link = home.join(".codex/skills/managed");
            create_skill(&real);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink_dir(&real, &link);
            for path in [&link, &real] {
                let path = path.to_str().unwrap();
                assert!(install_skill(path, "Shared Library")
                    .unwrap_err()
                    .contains("Magpie"));
                assert!(install_skill_to_shared_category(path, "uncategorized").is_err());
                assert!(move_skill_to_bin(path).is_err());
                assert!(uninstall_skill(path).is_err());
                assert_eq!(fs::read_link(&link).unwrap(), real);
                assert!(!real.is_symlink());
                assert!(real.join("SKILL.md").is_file());
                assert!(!real.join(SKILL_GATE_METADATA_FILE).exists());
            }
            assert!(!home.join("SharedSkills").exists());
            assert!(!home.join(".claude/skills/managed").exists());
        });
    }

    #[test]
    fn recovery_managed_roots_are_not_used_for_installs_moves_or_bin() {
        with_temp_home(|home| {
            let library = home.join(".config/magpie/library/skills");
            fs::create_dir_all(&library).unwrap();
            let root = home.join(".codex/skills");
            fs::create_dir_all(root.parent().unwrap()).unwrap();
            symlink_dir(&library, &root);
            let local = home.join(".claude/skills/local");
            create_skill(&local);
            let source = local.to_str().unwrap();
            assert!(install_skill(source, "Codex").is_err());
            let shared = home.join("SharedSkills/example");
            create_skill(&shared);
            assert!(move_shared_skill_to_agent_local(&shared, "Codex").is_err());
            settings::save_settings(&AppSettings {
                shared_library_path: root.to_string_lossy().to_string(),
                bin_path: root.join("unused").to_string_lossy().to_string(),
                ..Default::default()
            })
            .unwrap();
            assert!(move_skill_to_bin(source).is_err());
            assert!(install_skill_to_shared_category(source, "uncategorized").is_err());
            assert!(!local.is_symlink());
            assert!(local.join("SKILL.md").is_file());
            assert!(shared.join("SKILL.md").is_file());
            assert_eq!(fs::read_dir(&library).unwrap().count(), 0);
        });
    }

    #[test]
    fn recovery_occupied_destinations_including_empty_directories_stay_intact() {
        with_temp_home(|home| {
            let source = home.join("source");
            create_skill(&source);
            let dest = home.join("existing");
            fs::create_dir(&dest).unwrap();
            assert!(move_path_to_destination(&source, &dest).is_err());
            assert!(source.join("SKILL.md").is_file());
            assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        });
    }

    #[test]
    fn recovery_uncopyable_link_does_not_block_repairs_or_get_reassigned() {
        with_temp_home(|home| {
            let external = home.join("archive/example");
            create_skill(&external);
            symlink_dir(&home.join("offline"), &external.join("files"));
            let legacy = home.join(".codex/skills/example");
            fs::create_dir_all(legacy.parent().unwrap()).unwrap();
            symlink_dir(&external, &legacy);
            create_skill(&home.join("SharedSkills/example"));
            create_skill(&home.join("SharedSkills/other"));
            for _ in 0..2 {
                let rows = scan_all_skills().unwrap();
                assert_eq!(fs::read_link(&legacy).unwrap(), external);
                assert_eq!(rows.iter().filter(|s| s.name == "other").count(), 5);
                assert_eq!(rows.iter().filter(|s| s.name == "example").count(), 5);
            }
        });
    }

    #[test]
    fn recovery_relink_failure_leaves_the_shared_directory_intact() {
        with_temp_home(|home| {
            let copy = home.join("SharedSkills/example");
            create_skill(&copy);
            fs::write(copy.join("extra.txt"), "original").unwrap();
            let unsupported = PathBuf::from("x".repeat(8192));
            assert!(relink_shared_skill_to_external_source(&copy, &unsupported).is_err());
            assert_eq!(
                fs::read_to_string(copy.join("extra.txt")).unwrap(),
                "original"
            );
            assert!(!copy.is_symlink());
        });
    }

    #[test]
    fn recovery_repair_failure_keeps_conflicts_and_existing_registrations() {
        with_temp_home(|home| {
            let configs = get_agent_configs(&settings::load_settings().unwrap());
            let root = home.join(".codex/skills");
            let local = root.join("local");
            create_skill(&local);
            let external = home.join("external");
            create_skill(&external);
            let registration = root.join("linked");
            symlink_dir(&external, &registration);
            let unsupported = PathBuf::from("x".repeat(8192));
            for name in ["local", "linked"] {
                assert!(sync_to_configured_agents(
                    &configs,
                    &DetachedLinks::default(),
                    &unsupported,
                    name,
                    Some("Codex"),
                    LocalConflictStrategy::BackupAndReplace
                )
                .is_err());
            }
            assert!(local.join("SKILL.md").is_file());
            assert_eq!(fs::read_link(registration).unwrap(), external);
            assert_eq!(fs::read_dir(root).unwrap().count(), 2);
        });
    }

    #[test]
    fn recovery_failed_copy_leaves_no_partial_skill_or_merged_target() {
        with_temp_home(|home| {
            let source = home.join("source");
            create_skill(&source);
            let occupied = home.join("occupied");
            create_skill(&occupied);
            fs::write(occupied.join("SKILL.md"), "existing").unwrap();
            assert!(copy_dir_recursive(&source, &occupied).is_err());
            assert_eq!(
                fs::read_to_string(occupied.join("SKILL.md")).unwrap(),
                "existing"
            );
            symlink_dir(&home.join("missing"), &source.join("offline"));
            let dest = home.join("target");
            assert!(copy_dir_recursive(&source, &dest).is_err());
            assert!(!dest.exists());
            assert!(source.join("SKILL.md").is_file());
        });
    }

    #[test]
    fn recovery_copy_does_not_pull_a_linked_external_directory_into_a_skill() {
        with_temp_home(|home| {
            let source = home.join("source");
            create_skill(&source);
            let unrelated = home.join("outside");
            fs::create_dir(&unrelated).unwrap();
            fs::write(unrelated.join("notes.txt"), "private").unwrap();
            symlink_dir(&unrelated, &source.join("link"));
            let dest = home.join("target");
            assert!(copy_dir_recursive(&source, &dest).is_err());
            assert!(!dest.exists());
            assert_eq!(
                fs::read_to_string(unrelated.join("notes.txt")).unwrap(),
                "private"
            );
        });
    }

    #[test]
    fn recovery_file_match_checks_boundaries_and_the_last_byte() {
        with_temp_home(|home| {
            let left = home.join("left");
            let right = home.join("right");
            let mut bytes = vec![17; 3 * 65536 + 9];
            fs::write(&left, &bytes).unwrap();
            fs::write(&right, &bytes).unwrap();
            assert!(file_contents_match(&left, &right).unwrap());
            for index in [0, 65535, 65536, bytes.len() - 1] {
                bytes[index] += 1;
                fs::write(&right, &bytes).unwrap();
                assert!(!file_contents_match(&left, &right).unwrap());
                bytes[index] -= 1;
            }
            fs::write(&right, &bytes[..bytes.len() - 1]).unwrap();
            assert!(!file_contents_match(&left, &right).unwrap());
        });
    }

    #[test]
    fn recovery_missing_replacement_restores_the_original_and_never_overwrites_a_backup() {
        with_temp_home(|home| {
            let dest = home.join("local");
            create_skill(&dest);
            let existing = home.join("local.skill-gate-local-backup");
            create_skill(&existing);
            fs::write(existing.join("SKILL.md"), "previous backup").unwrap();
            let contents = fs::read(dest.join("SKILL.md")).unwrap();
            // The prepared entry is gone at the final rename.
            assert!(replace_entry(&dest, None, |_| Ok(())).is_err());
            assert_eq!(fs::read(dest.join("SKILL.md")).unwrap(), contents);
            let error = replace_entry(&dest, Some(&existing), |ready| {
                create_skill(ready);
                Ok(())
            });
            assert!(error.is_err());
            assert_eq!(fs::read(dest.join("SKILL.md")).unwrap(), contents);
            assert_eq!(
                fs::read(existing.join("SKILL.md")).unwrap(),
                b"previous backup"
            );
            assert_eq!(fs::read_dir(home).unwrap().count(), 2);
        });
    }

    #[test]
    fn recovery_copy_preserves_internal_links_without_recursing_into_the_source() {
        with_temp_home(|home| {
            let source = home.join("source");
            let dest = home.join("other/installed");
            create_skill(&source);
            fs::create_dir_all(source.join("refs/sub")).unwrap();
            fs::write(source.join("refs/guide.txt"), "guide").unwrap();
            symlink_dir(&source.join("refs"), &source.join("refs/sub/back"));
            symlink_dir(&source.join("refs"), &source.join("alias"));
            copy_dir_recursive(&source, &dest).unwrap();
            assert!(dest.join("alias").is_symlink());
            assert!(dest.join("refs/sub/back").is_symlink());
            fs::rename(&source, home.join("away")).unwrap();
            assert_eq!(
                fs::read_to_string(dest.join("alias/sub/back/guide.txt")).unwrap(),
                "guide"
            );
            assert!(copy_dir_recursive(&dest, &dest.join("sub/child")).is_err());
            assert!(!dest.join("sub").exists());
        });
    }

    #[test]
    fn codex_target_points_to_user_skills_directory() {
        with_temp_home(|home| {
            let codex_target = get_agent_paths()
                .into_iter()
                .find(|target| target.name == "Codex")
                .expect("missing Codex target");

            assert_eq!(
                codex_target.path,
                home.join(".codex").join("skills").to_string_lossy()
            );
        });
    }

    #[test]
    fn cursor_target_points_to_user_skills_directory() {
        with_temp_home(|home| {
            let cursor_target = get_agent_paths()
                .into_iter()
                .find(|target| target.name == "Cursor")
                .expect("missing Cursor target");

            assert_eq!(
                cursor_target.path,
                home.join(".cursor").join("skills").to_string_lossy()
            );
        });
    }

    #[test]
    fn bin_target_points_to_app_config_bin_directory() {
        with_temp_home(|_home| {
            let bin_target = get_agent_paths()
                .into_iter()
                .find(|target| target.name == "Bin")
                .expect("missing Bin target");

            assert!(
                bin_target.path.ends_with("skill-gate/bin"),
                "Bin target should live in the Skill Gate app config folder"
            );
        });
    }

    #[test]
    fn bin_target_uses_configured_bin_directory() {
        with_temp_home(|home| {
            let custom_bin = home.join("CustomSkillBin");
            settings::save_settings(&AppSettings {
                bin_path: custom_bin.to_string_lossy().to_string(),
                ..AppSettings::default()
            })
            .unwrap();

            let bin_target = get_agent_paths()
                .into_iter()
                .find(|target| target.name == "Bin")
                .expect("missing Bin target");

            assert_eq!(bin_target.path, custom_bin.to_string_lossy());
        });
    }

    #[test]
    fn moving_skill_to_bin_uses_configured_bin_directory() {
        with_temp_home(|home| {
            let custom_bin = home.join("CustomSkillBin");
            settings::save_settings(&AppSettings {
                bin_path: custom_bin.to_string_lossy().to_string(),
                ..AppSettings::default()
            })
            .unwrap();

            let codex_dir = home.join(".codex").join("skills");
            fs::create_dir_all(&codex_dir).unwrap();

            let skill_path = codex_dir.join("move-to-custom-bin");
            create_skill(&skill_path);

            move_skill_to_bin(skill_path.to_string_lossy().as_ref()).unwrap();

            assert!(
                custom_bin.join("move-to-custom-bin").exists(),
                "moved skill should land in the configured Bin folder"
            );
        });
    }

    #[test]
    fn moving_local_skill_to_bin_removes_original_and_scans_bin() {
        with_temp_home(|home| {
            let codex_dir = home.join(".codex").join("skills");
            fs::create_dir_all(&codex_dir).unwrap();

            let skill_path = codex_dir.join("remove-me");
            create_skill(&skill_path);

            move_skill_to_bin(skill_path.to_string_lossy().as_ref()).unwrap();

            assert!(!skill_path.exists(), "original skill should leave Codex");

            let bin_skill = scan_all_skills_raw()
                .unwrap()
                .into_iter()
                .find(|skill| skill.agent == "Bin" && skill.name == "remove-me")
                .expect("moved skill should be visible in Bin");

            assert!(Path::new(&bin_skill.path).exists());
            assert!(!bin_skill.is_symlink);
        });
    }

    #[test]
    fn moving_agent_symlink_to_bin_keeps_shared_source() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let codex_dir = home.join(".codex").join("skills");
            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();

            let shared_skill = shared_dir.join("linked-skill");
            create_skill(&shared_skill);
            let codex_link = codex_dir.join("linked-skill");
            symlink_dir(&shared_skill, &codex_link);

            move_skill_to_bin(codex_link.to_string_lossy().as_ref()).unwrap();

            assert!(shared_skill.exists(), "shared source should remain");
            assert!(
                !codex_link.exists() && !codex_link.is_symlink(),
                "agent symlink should leave Codex"
            );

            let bin_skill = scan_all_skills_raw()
                .unwrap()
                .into_iter()
                .find(|skill| skill.agent == "Bin" && skill.name == "linked-skill")
                .expect("moved symlink should be visible in Bin");

            assert!(bin_skill.is_symlink);
            assert_eq!(
                bin_skill.canonical_path,
                fs::canonicalize(&shared_skill)
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            );
        });
    }

    #[test]
    fn bin_detaches_only_the_selected_agent_until_restore() {
        with_temp_home(|home| {
            let shared = home.join("SharedSkills/linked-skill");
            let selected = home.join(".codex/skills/linked-skill");
            let other = home.join(".claude/skills/linked-skill");
            create_skill(&shared);
            assert_eq!(scan_all_skills().unwrap().len(), 5);
            move_skill_to_bin(selected.to_str().unwrap()).unwrap();
            assert!(other.is_symlink(), "a different agent must stay linked");
            for _ in 0..2 {
                let rows = scan_all_skills().unwrap();
                assert!(!selected.is_symlink(), "refresh must respect the removal");
                assert!(shared.join("SKILL.md").exists());
                assert_eq!(rows.iter().filter(|row| row.agent == "Bin").count(), 1);
                assert_eq!(rows.iter().filter(|row| row.agent == "Codex").count(), 0);
                assert_eq!(rows.len(), 5);
            }
            let stored = get_bin_root().unwrap().join("linked-skill");
            restore_bin_skill_to_agent(stored.to_str().unwrap(), "Codex").unwrap();
            assert_eq!(
                fs::canonicalize(&selected).unwrap(),
                fs::canonicalize(&shared).unwrap()
            );
            assert!(!stored.is_symlink());
            // A later accidental removal should be repaired normally again.
            fs::remove_file(&selected).unwrap();
            assert_eq!(scan_all_skills().unwrap().len(), 5);
            assert!(selected.is_symlink());
        });
    }

    #[test]
    fn bin_restores_the_original_agent_name_after_colliding_moves() {
        with_temp_home(|home| {
            let shared = home.join("SharedSkills/same");
            create_skill(&shared);
            let _ = scan_all_skills().unwrap();
            let a = home.join(".codex/skills/same");
            let b = home.join(".cursor/skills/same");
            move_skill_to_bin(a.to_str().unwrap()).unwrap();
            move_skill_to_bin(b.to_str().unwrap()).unwrap();
            let bin = get_bin_root().unwrap();
            assert!(bin.join("same").is_symlink());
            assert!(bin.join("same-1").is_symlink());
            restore_bin_skill_to_agent(bin.join("same-1").to_str().unwrap(), "Cursor").unwrap();
            assert!(b.is_symlink());
            assert!(!b.with_file_name("same-1").exists());
            let _ = scan_all_skills().unwrap();
            assert!(!a.is_symlink());
            assert!(b.is_symlink());
        });
    }

    #[test]
    fn bin_removal_survives_emptying_and_can_be_reversed_by_explicit_install() {
        with_temp_home(|home| {
            let shared = home.join("SharedSkills/example");
            let selected = home.join(".codex/skills/example");
            create_skill(&shared);
            let _ = scan_all_skills().unwrap();
            move_skill_to_bin(selected.to_str().unwrap()).unwrap();
            uninstall_skill(get_bin_root().unwrap().join("example").to_str().unwrap()).unwrap();
            let _ = scan_all_skills().unwrap();
            assert!(!selected.exists());
            install_skill(shared.to_str().unwrap(), "Codex").unwrap();
            assert!(selected.is_symlink());
            fs::remove_file(&selected).unwrap();
            let _ = scan_all_skills().unwrap();
            assert!(selected.is_symlink());
        });
    }

    #[test]
    fn bin_inside_library_is_not_rediscovered_as_a_shared_skill() {
        with_temp_home(|home| {
            let library = home.join("SharedSkills");
            let bin = library.join("Removed");
            settings::save_settings(&AppSettings {
                bin_path: bin.to_string_lossy().to_string(),
                ..AppSettings::default()
            })
            .unwrap();
            let skill = library.join("reference");
            create_skill(&skill);
            let _ = scan_all_skills().unwrap();
            move_skill_to_bin(skill.to_str().unwrap()).unwrap();
            let rows = scan_all_skills().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].agent, "Bin");
            assert!(bin.join("reference/SKILL.md").is_file());
            assert!(!home.join(".codex/skills/reference").exists());
            assert!(move_skill_to_bin(&rows[0].path).is_err());
        });
    }

    #[test]
    fn bin_cannot_be_inside_the_item_being_moved() {
        with_temp_home(|home| {
            let skill = home.join("SharedSkills/reference");
            create_skill(&skill);
            let _ = scan_all_skills().unwrap();
            let bin = skill.join("nested");
            settings::save_settings(&AppSettings {
                bin_path: bin.to_string_lossy().to_string(),
                ..AppSettings::default()
            })
            .unwrap();
            assert!(move_skill_to_bin(skill.to_str().unwrap()).is_err());
            assert!(skill.join("SKILL.md").is_file());
            assert!(!bin.exists());
            assert!(home.join(".codex/skills/reference").is_symlink());
        });
    }

    #[test]
    fn bin_choice_is_rolled_back_when_remove_or_restore_fails() {
        with_temp_home(|home| {
            let library = home.join("SharedSkills");
            let shared = library.join("example");
            let agent = home.join(".codex/skills/example");
            let stored = home.join("Bin/example");
            assert!(
                DetachedLinks::remove(&agent, &library, &shared, &stored, || Err("failed".into()))
                    .is_err()
            );
            assert!(!DetachedLinks::load().unwrap().contains(&agent, &library));
            DetachedLinks::remove(&agent, &library, &shared, &stored, || Ok(())).unwrap();
            assert!(DetachedLinks::restore(&agent, || Err("failed".into())).is_err());
            let choices = DetachedLinks::load().unwrap();
            assert!(choices.contains(&agent, &library));
            assert!(!choices.contains(&agent, &home.join("Other")));
        });
    }

    #[test]
    fn invalid_saved_folders_never_trigger_fallback_repairs_or_moves() {
        with_temp_home(|home| {
            let shared = home.join("SharedSkills/reference");
            let local = home.join(".codex/skills/reference");
            create_skill(&shared);
            create_skill(&local);
            fs::write(local.join("SKILL.md"), "keep this local version").unwrap();
            let path = settings::settings_path().unwrap();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            for bad in [
                r#"{"shared_library_path":"relative"}"#,
                r#"{"bin_path":"  "}"#,
                "{",
            ] {
                fs::write(&path, bad).unwrap();
                assert!(scan_all_skills().is_err());
                assert!(!local.is_symlink());
                assert!(!home.join(".claude/skills/reference").exists());
                assert!(reconcile_shared_library_targets().is_err());
                assert!(move_skill_to_bin(local.to_str().unwrap()).is_err());
                assert!(install_skill(local.to_str().unwrap(), "Cursor").is_err());
                assert_eq!(
                    fs::read_to_string(local.join("SKILL.md")).unwrap(),
                    "keep this local version"
                );
                assert_eq!(fs::read_to_string(&path).unwrap(), bad);
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn offline_configuration_is_not_a_new_installation() {
        with_temp_home(|home| {
            let shared = home.join("SharedSkills/reference");
            create_skill(&shared);
            let path = settings::settings_path().unwrap();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(home.join("unmounted/settings.json"), &path).unwrap();
            assert!(scan_all_skills().is_err());
            assert!(!home.join(".codex/skills/reference").exists());
            assert!(settings::load_settings().is_err());
            assert!(path.is_symlink());
        });
    }

    #[test]
    #[cfg(unix)]
    fn offline_settings_folder_or_detached_preferences_never_restore_links() {
        with_temp_home(|home| {
            let shared = home.join("SharedSkills/reference");
            create_skill(&shared);
            let current = home.join(".config/skill-gate");
            fs::create_dir_all(home.join(".config/skill-hub")).unwrap();
            symlink_dir(&home.join("unmounted/settings"), &current);
            assert!(scan_all_skills().is_err());
            assert!(current.is_symlink());
            assert!(!home.join(".codex/skills/reference").exists());
            fs::remove_file(&current).unwrap();
            fs::create_dir(&current).unwrap();
            let removed = current.join("detached-links.json");
            std::os::unix::fs::symlink(home.join("unmounted/choices"), &removed).unwrap();
            assert_eq!(scan_all_skills().unwrap().len(), 1);
            assert!(reconcile_shared_library_targets().is_err());
            assert!(removed.is_symlink());
            assert!(!home.join(".codex/skills/reference").exists());
        });
    }

    #[test]
    fn bin_unreadable_link_preferences_disable_automatic_repairs() {
        with_temp_home(|home| {
            let shared = home.join("SharedSkills/reference");
            create_skill(&shared);
            let path = settings::config_root().unwrap().join("detached-links.json");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "{").unwrap();
            assert_eq!(scan_all_skills().unwrap().len(), 1);
            assert!(reconcile_shared_library_targets().is_err());
            assert!(!home.join(".codex/skills/reference").exists());
            assert_eq!(fs::read_to_string(&path).unwrap(), "{");
        });
    }

    #[test]
    fn moving_shared_skill_to_bin_removes_agent_symlinks() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let claude_dir = home.join(".claude").join("skills");
            let codex_dir = home.join(".codex").join("skills");
            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();

            let shared_skill = shared_dir.join("shared-remove");
            create_skill(&shared_skill);
            let claude_link = claude_dir.join("shared-remove");
            let codex_link = codex_dir.join("shared-remove");
            symlink_dir(&shared_skill, &claude_link);
            symlink_dir(&shared_skill, &codex_link);

            move_skill_to_bin(shared_skill.to_string_lossy().as_ref()).unwrap();

            assert!(
                !shared_skill.exists(),
                "shared source should move out of Shared Library"
            );
            assert!(
                !claude_link.exists() && !claude_link.is_symlink(),
                "Claude symlink should be removed"
            );
            assert!(
                !codex_link.exists() && !codex_link.is_symlink(),
                "Codex symlink should be removed"
            );

            let bin_skill = scan_all_skills_raw()
                .unwrap()
                .into_iter()
                .find(|skill| skill.agent == "Bin" && skill.name == "shared-remove")
                .expect("shared skill should be visible in Bin");

            assert!(!bin_skill.is_symlink);
        });
    }

    #[test]
    fn restoring_bin_skill_to_agent_moves_out_of_bin() {
        with_temp_home(|home| {
            let bin_dir = home.join("SkillBin");
            settings::save_settings(&AppSettings {
                bin_path: bin_dir.to_string_lossy().to_string(),
                ..AppSettings::default()
            })
            .unwrap();

            let codex_dir = home.join(".codex").join("skills");
            fs::create_dir_all(&codex_dir).unwrap();
            fs::create_dir_all(&bin_dir).unwrap();

            let bin_skill = bin_dir.join("restore-me");
            create_skill(&bin_skill);

            batch_migrate_skills(
                vec![SkillInfo {
                    name: String::from("restore-me"),
                    description: String::new(),
                    path: bin_skill.to_string_lossy().to_string(),
                    canonical_path: bin_skill.to_string_lossy().to_string(),
                    agent: String::from(BIN_AGENT_NAME),
                    is_symlink: false,
                    managed_by_magpie: false,
                    category: None,
                    category_assignment_mode: None,
                    category_confidence: None,
                    category_classified_at: None,
                    version: None,
                    source: None,
                }],
                "Codex",
            )
            .unwrap();

            assert!(
                !bin_skill.exists(),
                "restored skill should be removed from Bin"
            );
            assert!(
                codex_dir.join("restore-me").exists(),
                "restored skill should move to the target agent"
            );
        });
    }

    #[test]
    fn restoring_bin_skill_to_shared_category_moves_out_of_bin() {
        with_temp_home(|home| {
            let bin_dir = home.join("SkillBin");
            let shared_dir = home.join("SharedSkills");
            settings::save_settings(&AppSettings {
                bin_path: bin_dir.to_string_lossy().to_string(),
                shared_library_path: shared_dir.to_string_lossy().to_string(),
                ..AppSettings::default()
            })
            .unwrap();

            fs::create_dir_all(&bin_dir).unwrap();
            let bin_skill = bin_dir.join("restore-shared");
            create_skill(&bin_skill);

            install_skill_to_shared_category(bin_skill.to_string_lossy().as_ref(), "data-analysis")
                .unwrap();

            assert!(
                !bin_skill.exists(),
                "restored shared skill should be removed from Bin"
            );
            assert!(
                shared_dir
                    .join("data-analysis")
                    .join("restore-shared")
                    .exists(),
                "restored skill should move into the target Shared Library category"
            );
        });
    }

    #[test]
    fn symlinked_skills_are_sorted_before_local_skills() {
        let mut skills = vec![
            test_skill("alpha-local", "/tmp/alpha-local", false),
            test_skill("zeta-link", "/tmp/zeta-link", true),
            test_skill("beta-link", "/tmp/beta-link", true),
            test_skill("delta-local", "/tmp/delta-local", false),
        ];

        sort_skills(&mut skills);

        let ordered: Vec<_> = skills
            .into_iter()
            .map(|skill| (skill.name, skill.is_symlink))
            .collect();

        assert_eq!(
            ordered,
            vec![
                (String::from("beta-link"), true),
                (String::from("zeta-link"), true),
                (String::from("alpha-local"), false),
                (String::from("delta-local"), false),
            ]
        );
    }

    #[test]
    fn migration_results_identify_failed_paths_and_continue_after_an_error() {
        with_temp_home(|home| {
            let source = home.join(".codex/skills");
            let library = home.join(".config/magpie/library/skills/managed");
            create_skill(&library);
            create_skill(&source.join("ok"));
            symlink_dir(&library, &source.join("managed"));
            let rows = ["missing", "managed", "ok"].map(|item| {
                test_skill(
                    "Same name",
                    source.join(item).to_str().unwrap(),
                    item == "managed",
                )
            });
            let report = batch_migrate_skills(rows.to_vec(), "Shared Library").unwrap();
            assert_eq!(report.succeeded, [rows[2].path.clone()]);
            assert_eq!(report.failures.len(), 2);
            assert_eq!(report.failures[0].path, rows[0].path);
            assert_eq!(report.failures[1].path, rows[1].path);
            assert!(report.failures[1].error.contains("Magpie"));
            assert_eq!(fs::read_link(&rows[1].path).unwrap(), library);
            assert!(home.join("SharedSkills/uncategorized/ok/SKILL.md").exists());
        });
    }

    #[test]
    fn migrating_symlinked_skill_to_shared_library_moves_the_real_directory() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let claude_dir = home.join(".claude").join("skills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();

            let canonical_skill = claude_dir.join("move-me");
            create_skill(&canonical_skill);

            let antigravity_link = antigravity_dir.join("move-me");
            symlink_dir(&canonical_skill, &antigravity_link);

            batch_migrate_skills(
                vec![SkillInfo {
                    name: String::from("move-me"),
                    description: String::new(),
                    path: antigravity_link.to_string_lossy().to_string(),
                    canonical_path: canonical_skill.to_string_lossy().to_string(),
                    agent: String::from("Antigravity"),
                    is_symlink: true,
                    managed_by_magpie: false,
                    category: None,
                    category_assignment_mode: None,
                    category_confidence: None,
                    category_classified_at: None,
                    version: None,
                    source: None,
                }],
                "Shared Library",
            )
            .unwrap();

            let shared_copy = shared_dir.join("uncategorized").join("move-me");
            assert!(shared_copy.exists(), "shared library copy should exist");
            assert!(
                !shared_copy.is_symlink(),
                "shared library should contain the real directory, not another symlink"
            );
            assert!(
                canonical_skill.is_symlink(),
                "original real directory should become a symlink back to the shared library"
            );
        });
    }

    #[test]
    fn installing_non_shared_skill_to_agent_copies_directory() {
        with_temp_home(|home| {
            let claude_dir = home.join(".claude").join("skills");
            let codex_dir = home.join(".codex").join("skills");

            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();

            let source_skill = claude_dir.join("copy-me");
            create_skill(&source_skill);

            install_skill(source_skill.to_string_lossy().as_ref(), "Codex").unwrap();

            let copied_skill = codex_dir.join("copy-me");
            assert!(copied_skill.exists(), "copied skill should exist in Codex");
            assert!(
                !copied_skill.is_symlink(),
                "non-shared installs should be copied, not symlinked"
            );
        });
    }

    #[test]
    fn moving_skill_to_shared_library_links_all_agents() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let claude_dir = home.join(".claude").join("skills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");
            let codex_dir = home.join(".codex").join("skills");

            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();

            let source_skill = claude_dir.join("share-me");
            create_skill(&source_skill);

            install_skill(source_skill.to_string_lossy().as_ref(), "Shared Library").unwrap();

            let shared_skill = shared_dir.join("uncategorized").join("share-me");
            assert!(shared_skill.exists(), "shared skill should exist");
            assert!(
                !shared_skill.is_symlink(),
                "shared skill should be real content"
            );

            for linked_path in [
                claude_dir.join("share-me"),
                antigravity_dir.join("share-me"),
                codex_dir.join("share-me"),
            ] {
                assert!(
                    linked_path.is_symlink(),
                    "expected {:?} to be a symlink after sharing",
                    linked_path
                );
                assert_eq!(
                    fs::canonicalize(&linked_path).unwrap(),
                    fs::canonicalize(&shared_skill).unwrap(),
                    "shared agent link should resolve to the shared library copy"
                );
            }
        });
    }

    #[test]
    fn scanning_repairs_missing_shared_library_links() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let claude_dir = home.join(".claude").join("skills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");
            let codex_dir = home.join(".codex").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();

            let shared_skill = shared_dir.join("repair-me");
            create_skill(&shared_skill);

            let _ = scan_all_skills().unwrap();

            for linked_path in [
                claude_dir.join("repair-me"),
                antigravity_dir.join("repair-me"),
                codex_dir.join("repair-me"),
            ] {
                assert!(
                    linked_path.is_symlink(),
                    "expected {:?} to be repaired into a symlink",
                    linked_path
                );
                assert_eq!(
                    fs::canonicalize(&linked_path).unwrap(),
                    fs::canonicalize(&shared_skill).unwrap(),
                    "repaired link should resolve to the shared library copy"
                );
            }
        });
    }

    #[test]
    fn scanning_relinks_stale_agent_symlinks_to_shared_library() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");
            let legacy_dir = home.join(".agents").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();
            fs::create_dir_all(&legacy_dir).unwrap();

            let legacy_skill = legacy_dir.join("repair-me");
            create_skill(&legacy_skill);

            let shared_skill = shared_dir.join("repair-me");
            copy_dir_recursive(&legacy_skill, &shared_skill).unwrap();

            let stale_link = antigravity_dir.join("repair-me");
            symlink_dir(&legacy_skill, &stale_link);

            let _ = scan_all_skills().unwrap();

            assert!(
                stale_link.is_symlink(),
                "stale Antigravity entry should still be a symlink after repair"
            );
            assert_eq!(
                fs::canonicalize(&stale_link).unwrap(),
                fs::canonicalize(&shared_skill).unwrap(),
                "stale Antigravity link should be repointed to Shared Library"
            );
        });
    }

    #[test]
    fn normalizing_relinks_shared_copy_back_to_external_source() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");
            let external_dir = home.join(".agents").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();
            fs::create_dir_all(&external_dir).unwrap();

            let external_skill = external_dir.join("drive-skill");
            create_skill(&external_skill);

            let shared_copy = shared_dir.join("drive-skill");
            copy_dir_recursive(&external_skill, &shared_copy).unwrap();

            let antigravity_link = antigravity_dir.join("drive-skill");
            symlink_dir(&external_skill, &antigravity_link);

            let _ = scan_all_skills().unwrap();

            assert!(
                shared_copy.is_symlink(),
                "shared copy should be relinked back to the external source"
            );
            assert_eq!(
                fs::canonicalize(&shared_copy).unwrap(),
                fs::canonicalize(&external_skill).unwrap(),
                "shared library entry should resolve to the external source"
            );
            assert!(
                antigravity_link.is_symlink(),
                "agent symlink should stay a symlink for shared external sources"
            );
            assert_eq!(
                fs::canonicalize(&antigravity_link).unwrap(),
                fs::canonicalize(&external_skill).unwrap(),
                "agent symlink should keep pointing at the external source"
            );
        });
    }

    #[test]
    fn reconciling_shared_library_targets_backs_up_local_conflicts_and_links_agents() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();

            let shared_skill = shared_dir.join("react-best-practices");
            create_skill(&shared_skill);
            fs::write(
                shared_skill.join("SKILL.md"),
                "---\nname: vercel-react-best-practices\nsource: https://github.com/vercel-labs/agent-skills/tree/main/skills/react-best-practices\n---\nbody",
            )
            .unwrap();

            let antigravity_local = antigravity_dir.join("react-best-practices");
            create_skill(&antigravity_local);
            fs::write(
                antigravity_local.join("SKILL.md"),
                "---\nname: react-best-practices\nsource: community\n---\nbody",
            )
            .unwrap();

            let result = reconcile_shared_library_targets().unwrap();

            assert!(
                antigravity_local.is_symlink(),
                "agent local conflict should be replaced with a shared symlink"
            );
            assert_eq!(
                fs::canonicalize(&antigravity_local).unwrap(),
                fs::canonicalize(&shared_skill).unwrap(),
                "agent link should resolve to the shared library skill"
            );

            let backups = fs::read_dir(&antigravity_dir)
                .unwrap()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .filter(|name| name.starts_with("react-best-practices.skill-gate-local-backup"))
                .collect::<Vec<_>>();

            assert_eq!(
                backups.len(),
                1,
                "expected one backup of the local conflict"
            );
            assert!(
                result.contains("backed up 1 conflicts"),
                "summary should mention the backup operation"
            );
        });
    }

    #[test]
    fn scanning_uses_configured_shared_library_path_and_replaces_antigravity_conflicts() {
        with_temp_home(|home| {
            let shared_dir = home.join("Mounted Skill Library");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();

            settings::save_settings(&AppSettings {
                shared_library_path: shared_dir.to_string_lossy().to_string(),
                ..AppSettings::default()
            })
            .unwrap();

            let shared_target = get_agent_paths()
                .into_iter()
                .find(|target| target.name == "Shared Library")
                .expect("missing Shared Library target");
            assert_eq!(
                shared_target.path,
                shared_dir.to_string_lossy(),
                "scanner should use the configured shared library path instead of the default"
            );

            let shared_skill = shared_dir.join("react-best-practices");
            create_skill(&shared_skill);
            fs::write(
                shared_skill.join("SKILL.md"),
                "---\nname: vercel-react-best-practices\nsource: https://github.com/vercel-labs/agent-skills/tree/main/skills/react-best-practices\n---\nbody",
            )
            .unwrap();

            let antigravity_local = antigravity_dir.join("react-best-practices");
            create_skill(&antigravity_local);
            fs::write(
                antigravity_local.join("SKILL.md"),
                "---\nname: react-best-practices\nsource: community\n---\nbody",
            )
            .unwrap();

            let scanned = scan_all_skills().unwrap();

            assert!(
                antigravity_local.is_symlink(),
                "scan should replace the conflicting Antigravity local copy with a shared symlink"
            );
            assert!(
                shared_skill.exists(),
                "shared skill should remain in the configured shared library after scan"
            );
            assert_eq!(
                fs::read_link(&antigravity_local).unwrap(),
                shared_skill,
                "Antigravity conflict should be repointed to the configured shared library"
            );

            let antigravity_skill = scanned
                .into_iter()
                .find(|skill| {
                    skill.agent == "Antigravity"
                        && skill.path == antigravity_local.to_string_lossy()
                })
                .expect("missing scanned Antigravity skill");
            assert!(
                antigravity_skill.is_symlink,
                "scanned Antigravity skill should be marked as a symlink after repair"
            );

            let backups = fs::read_dir(&antigravity_dir)
                .unwrap()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .filter(|name| name.starts_with("react-best-practices.skill-gate-local-backup"))
                .collect::<Vec<_>>();

            assert_eq!(
                backups.len(),
                1,
                "expected one backup of the local conflict"
            );
        });
    }

    #[test]
    fn migrating_shared_skill_to_agent_makes_target_local_and_removes_shared_links() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let claude_dir = home.join(".claude").join("skills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");
            let codex_dir = home.join(".codex").join("skills");
            let cursor_dir = home.join(".cursor").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();
            fs::create_dir_all(&cursor_dir).unwrap();

            let shared_skill = shared_dir.join("detach-me");
            create_skill(&shared_skill);

            symlink_dir(&shared_skill, &claude_dir.join("detach-me"));
            symlink_dir(&shared_skill, &antigravity_dir.join("detach-me"));
            symlink_dir(&shared_skill, &codex_dir.join("detach-me"));
            symlink_dir(&shared_skill, &cursor_dir.join("detach-me"));

            batch_migrate_skills(
                vec![SkillInfo {
                    name: String::from("detach-me"),
                    description: String::new(),
                    path: shared_skill.to_string_lossy().to_string(),
                    canonical_path: shared_skill.to_string_lossy().to_string(),
                    agent: String::from("Shared Library"),
                    is_symlink: false,
                    managed_by_magpie: false,
                    category: None,
                    category_assignment_mode: None,
                    category_confidence: None,
                    category_classified_at: None,
                    version: None,
                    source: None,
                }],
                "Codex",
            )
            .unwrap();

            let codex_local = codex_dir.join("detach-me");
            assert!(
                codex_local.exists() && !codex_local.is_symlink(),
                "target agent should keep a local copy"
            );
            assert!(
                !shared_skill.exists(),
                "shared library source should be removed after detaching"
            );
            assert!(
                !claude_dir.join("detach-me").exists()
                    && !claude_dir.join("detach-me").is_symlink(),
                "Claude symlink should be removed"
            );
            assert!(
                !antigravity_dir.join("detach-me").exists()
                    && !antigravity_dir.join("detach-me").is_symlink(),
                "Antigravity symlink should be removed"
            );
            assert!(
                !cursor_dir.join("detach-me").exists()
                    && !cursor_dir.join("detach-me").is_symlink(),
                "Cursor symlink should be removed"
            );
        });
    }

    #[test]
    fn uninstalling_shared_skill_removes_agent_symlinks() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let claude_dir = home.join(".claude").join("skills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");
            let codex_dir = home.join(".codex").join("skills");
            let cursor_dir = home.join(".cursor").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();
            fs::create_dir_all(&cursor_dir).unwrap();

            let shared_skill = shared_dir.join("remove-me");
            create_skill(&shared_skill);

            symlink_dir(&shared_skill, &claude_dir.join("remove-me"));
            symlink_dir(&shared_skill, &antigravity_dir.join("remove-me"));
            symlink_dir(&shared_skill, &codex_dir.join("remove-me"));
            symlink_dir(&shared_skill, &cursor_dir.join("remove-me"));

            uninstall_skill(shared_skill.to_string_lossy().as_ref()).unwrap();

            assert!(!shared_skill.exists(), "shared skill should be removed");
            assert!(
                !claude_dir.join("remove-me").exists()
                    && !claude_dir.join("remove-me").is_symlink(),
                "Claude link should be removed"
            );
            assert!(
                !antigravity_dir.join("remove-me").exists()
                    && !antigravity_dir.join("remove-me").is_symlink(),
                "Antigravity link should be removed"
            );
            assert!(
                !codex_dir.join("remove-me").exists() && !codex_dir.join("remove-me").is_symlink(),
                "Codex link should be removed"
            );
            assert!(
                !cursor_dir.join("remove-me").exists()
                    && !cursor_dir.join("remove-me").is_symlink(),
                "Cursor link should be removed"
            );
        });
    }

    #[test]
    fn scanning_migrates_non_shared_symlinked_skills_to_local_copies() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let claude_dir = home.join(".claude").join("skills");
            let external_dir = home.join(".agents").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&external_dir).unwrap();

            let external_skill = external_dir.join("legacy-link");
            create_skill(&external_skill);

            let claude_link = claude_dir.join("legacy-link");
            symlink_dir(&external_skill, &claude_link);

            let skills = scan_all_skills().unwrap();
            let claude_skill = skills
                .iter()
                .find(|skill| skill.agent == "Claude Code" && skill.name == "legacy-link")
                .expect("expected Claude skill after scan");

            assert!(
                !claude_link.is_symlink(),
                "legacy non-shared symlink should be replaced with a real directory"
            );
            assert!(
                claude_link.join("SKILL.md").exists(),
                "migrated local copy should contain the copied skill files"
            );
            assert!(
                !claude_skill.is_symlink,
                "scanner should report migrated legacy skill as local"
            );
        });
    }

    #[test]
    fn scanning_keeps_magpie_links_even_when_a_shared_copy_matches() {
        with_temp_home(|home| {
            let agent = home.join(".codex/skills");
            let library = home.join(".config/magpie/library/skills");
            fs::create_dir_all(&agent).unwrap();
            for name in ["external-only", "same", "different"] {
                let managed = library.join(name);
                create_skill(&managed);
                symlink_dir(&managed, &agent.join(name));
                if name != "external-only" {
                    let shared = home.join("SharedSkills").join(name);
                    create_skill(&shared);
                    if name == "different" {
                        fs::write(shared.join("SKILL.md"), "local edition").unwrap();
                    }
                }
            }
            for _ in 0..2 {
                let rows = scan_all_skills().unwrap();
                assert_eq!(rows.iter().filter(|row| row.managed_by_magpie).count(), 3);
                assert!(rows
                    .iter()
                    .all(|row| row.managed_by_magpie == (row.agent == "Codex")));
                assert_eq!(
                    rows.iter()
                        .filter(|row| row.agent == "Codex" && row.is_symlink)
                        .count(),
                    3
                );
                for name in ["external-only", "same", "different"] {
                    assert_eq!(fs::read_link(agent.join(name)).unwrap(), library.join(name));
                }
                assert!(!home.join("SharedSkills/same").is_symlink());
                assert!(!home.join(".claude/skills/external-only").exists());
                assert_eq!(
                    fs::read_to_string(home.join("SharedSkills/different/SKILL.md")).unwrap(),
                    "local edition"
                );
            }
            reconcile_shared_library_targets().unwrap();
            assert_eq!(
                fs::read_link(agent.join("different")).unwrap(),
                library.join("different")
            );
        });
    }

    #[test]
    fn scanning_keeps_dangling_managed_links_and_never_mirrors_a_managed_root() {
        with_temp_home(|home| {
            let library = home.join(".config/magpie/library/skills");
            let agent = home.join(".claude/skills");
            fs::create_dir_all(&agent).unwrap();
            symlink_dir(&library.join("offline"), &agent.join("offline"));
            create_skill(&home.join("SharedSkills/offline"));
            let _ = scan_all_skills().unwrap();
            assert_eq!(
                fs::read_link(agent.join("offline")).unwrap(),
                library.join("offline")
            );
            create_skill(&library.join("private-item"));
            settings::save_settings(&AppSettings {
                shared_library_path: library.to_string_lossy().to_string(),
                ..AppSettings::default()
            })
            .unwrap();
            let rows = scan_all_skills().unwrap();
            assert_eq!(
                rows.iter().filter(|row| row.name == "private-item").count(),
                1
            );
            assert!(!agent.join("private-item").exists());
        });
    }

    #[test]
    fn inventory_skips_unrelated_folders_hidden_categories_and_external_collections() {
        with_temp_home(|home| {
            let external = home.join("unrelated");
            fs::create_dir_all(&external).unwrap();
            fs::write(external.join("notes.txt"), "work").unwrap();
            create_skill(&external.join("example"));
            let folders = [
                ".claude/skills",
                ".gemini/antigravity/skills",
                ".cursor/skills",
                ".codex/skills",
                "SharedSkills",
            ];
            for folder in folders {
                let dir = home.join(folder);
                fs::create_dir_all(dir.join("personal")).unwrap();
                fs::write(dir.join("personal/notes.txt"), "keep").unwrap();
                create_skill(&dir.join(".hidden"));
                create_skill(&dir.join(".system/vendor"));
                symlink_dir(&external, &dir.join("other-project"));
            }
            let bin = get_bin_root().unwrap();
            fs::create_dir_all(bin.join("misc")).unwrap();
            fs::write(bin.join("misc/notes.txt"), "keep").unwrap();
            for _ in 0..2 {
                let rows = scan_all_skills().unwrap();
                assert!(rows.is_empty(), "unrelated entries: {}", rows.len());
                for folder in folders {
                    assert_eq!(
                        fs::read_link(home.join(folder).join("other-project")).unwrap(),
                        external
                    );
                    assert_eq!(fs::read_dir(home.join(folder)).unwrap().count(), 4);
                }
                assert_eq!(
                    fs::read_to_string(bin.join("misc/notes.txt")).unwrap(),
                    "keep"
                );
            }
        });
    }

    #[test]
    fn inventory_avoids_replacing_unrelated_entries_with_matching_shared_names() {
        with_temp_home(|home| {
            let agent = home.join(".claude/skills");
            fs::create_dir_all(agent.join("folder")).unwrap();
            fs::write(agent.join("folder/work.txt"), "keep").unwrap();
            fs::write(agent.join("plain"), "keep").unwrap();
            let other = home.join("not-a-skill");
            fs::create_dir_all(&other).unwrap();
            symlink_dir(&other, &agent.join("linked"));
            let missing = home.join("offline-other");
            symlink_dir(&missing, &agent.join("offline"));
            for name in ["folder", "plain", "linked", "offline"] {
                create_skill(&home.join("SharedSkills").join(name));
            }
            let _ = scan_all_skills().unwrap();
            reconcile_shared_library_targets().unwrap();
            assert_eq!(
                fs::read_to_string(agent.join("folder/work.txt")).unwrap(),
                "keep"
            );
            assert_eq!(fs::read_to_string(agent.join("plain")).unwrap(), "keep");
            assert_eq!(fs::read_link(agent.join("linked")).unwrap(), other);
            assert_eq!(fs::read_link(agent.join("offline")).unwrap(), missing);
            assert_eq!(fs::read_dir(agent).unwrap().count(), 4);
            assert!(home.join(".codex/skills/folder").is_symlink());
        });
    }

    #[test]
    fn inventory_rechecks_instructions_before_acting_on_a_stale_row() {
        with_temp_home(|home| {
            let path = home.join(".claude/skills/tool");
            create_skill(&path);
            let stale = scan_all_skills().unwrap();
            assert_eq!(stale.len(), 1);
            fs::rename(path.join("SKILL.md"), path.join("working-draft.md")).unwrap();
            let name = path.to_str().unwrap();
            assert!(move_skill_to_bin(name).is_err());
            assert!(uninstall_skill(name).is_err());
            assert!(install_skill(name, "Shared Library").is_err());
            assert!(install_skill_to_shared_category(name, "creative-media").is_err());
            assert_eq!(
                batch_migrate_skills(stale, "Codex").unwrap().failures.len(),
                1
            );
            assert!(path.join("working-draft.md").is_file());
            assert!(!path.is_symlink());
            assert!(!home.join("SharedSkills").exists());
        });
    }

    #[test]
    fn scanner_keeps_internal_backups_out_of_active_results() {
        with_temp_home(|home| {
            let source = home.join("SharedSkills/example");
            create_skill(&source);
            for path in [".codex/skills", ".claude/skills"] {
                let dir = home.join(path);
                create_skill(&dir.join("example"));
                create_skill(&dir.join("example.skill-gate-local-backup-custom"));
                create_skill(&dir.join(".example.skill-gate-migrate-3"));
            }
            let skills = scan_all_skills().unwrap();
            assert_eq!(skills.iter().filter(|row| row.name == "example").count(), 5);
            assert_eq!(
                skills
                    .iter()
                    .filter(|row| row.name.ends_with("-custom"))
                    .count(),
                2
            );
            assert_eq!(skills.len(), 7);
            assert!(home
                .join(".codex/skills/example.skill-gate-local-backup-0/SKILL.md")
                .is_file());
            assert!(home
                .join(".claude/skills/.example.skill-gate-migrate-3/SKILL.md")
                .is_file());
        });
    }

    #[test]
    fn metadata_prefers_top_level_fields_in_bom_and_crlf_documents() {
        let content = "\u{feff}---\r\nname: 正本\r\nsource: repo\r\nmetadata:\r\n  name: 別名\r\n  source: old\r\n---\r\nBody\r\n";
        let parsed = parse_skill_frontmatter(content);
        assert_eq!(parsed.name.as_deref(), Some("正本"));
        assert_eq!(parsed.source.as_deref(), Some("repo"));
        assert_eq!(fallback_description(content).as_deref(), Some("Body"));
    }

    #[test]
    fn metadata_parser_extracts_version_and_source() {
        let metadata = parse_skill_frontmatter(
            r#"---
name: demo-skill
description: "A demo skill"
version: 1.2.3
source: "https://github.com/example/skills/tree/main/demo-skill"
---

body"#,
        );

        assert_eq!(metadata.name.as_deref(), Some("demo-skill"));
        assert_eq!(metadata.description.as_deref(), Some("A demo skill"));
        assert_eq!(metadata.version.as_deref(), Some("1.2.3"));
        assert_eq!(
            metadata.source.as_deref(),
            Some("https://github.com/example/skills/tree/main/demo-skill")
        );
    }

    #[test]
    fn metadata_parser_extracts_folded_block_description() {
        let metadata = parse_skill_frontmatter(
            r#"---
name: demo-skill
description: >
  WWT design system, brand rules, and component patterns.
  Use when building new UI components.
metadata:
  author: wwt
---

body"#,
        );

        assert_eq!(metadata.name.as_deref(), Some("demo-skill"));
        assert_eq!(
            metadata.description.as_deref(),
            Some(
                "WWT design system, brand rules, and component patterns. Use when building new UI components."
            )
        );
    }

    #[test]
    fn metadata_parser_extracts_literal_block_description() {
        let metadata = parse_skill_frontmatter(
            r#"---
name: demo-skill
description: |
  First line.
  Second line.
version: 1.2.3
---

body"#,
        );

        assert_eq!(metadata.name.as_deref(), Some("demo-skill"));
        assert_eq!(
            metadata.description.as_deref(),
            Some("First line.\nSecond line.")
        );
        assert_eq!(metadata.version.as_deref(), Some("1.2.3"));
    }

    #[test]
    fn category_sidecar_invalid_slug_falls_back_to_none() {
        let metadata =
            parse_skill_gate_metadata(r#"{"category_assignment":{"mode":"auto","slug":"wrong"}}"#);

        assert!(metadata.category_assignment.is_none());
    }

    #[test]
    fn installing_skill_to_shared_library_without_classifier_places_it_in_uncategorized() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let claude_dir = home.join(".claude").join("skills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");
            let codex_dir = home.join(".codex").join("skills");

            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();

            let source_skill = claude_dir.join("share-me");
            create_skill(&source_skill);

            install_skill(source_skill.to_string_lossy().as_ref(), "Shared Library").unwrap();

            let shared_skill = shared_dir.join("uncategorized").join("share-me");
            assert!(
                shared_skill.exists(),
                "shared skill should exist in uncategorized"
            );
            assert!(
                shared_skill.join(SKILL_GATE_METADATA_FILE).exists(),
                "shared install should write sidecar metadata"
            );
        });
    }

    #[test]
    fn missing_provider_cannot_move_existing_skills_to_uncategorized() {
        with_temp_home(|home| {
            let selected = home.join("SharedSkills/data-analysis/items");
            create_skill(&selected);
            // Previously saved settings can predate provider validation.
            settings::save_private_json(
                &settings::settings_path().unwrap(),
                &AppSettings {
                    categorization_enabled: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let result =
                auto_categorize_shared_skills(vec![selected.to_string_lossy().into_owned()]);
            assert!(result.is_err());
            assert!(selected.join("SKILL.md").exists());
            assert!(!selected.join(SKILL_GATE_METADATA_FILE).exists());
            assert!(!home.join("SharedSkills/uncategorized/items").exists());
        });
    }

    #[test]
    fn category_updates_preserve_custom_fields_in_current_and_legacy_documents() {
        with_temp_home(|home| {
            for (index, file) in [SKILL_GATE_METADATA_FILE, LEGACY_SKILL_HUB_METADATA_FILE]
                .iter()
                .enumerate()
            {
                let skill = home.join("SharedSkills").join(format!("item-{index}"));
                create_skill(&skill);
                fs::write(
                    skill.join(file),
                    r#"{"custom":{"label":"保留"},"category_assignment":{"origin":"manual-list"}}"#,
                )
                .unwrap();
                move_shared_skill_to_category(skill.to_str().unwrap(), "data-analysis").unwrap();
                let dest = home
                    .join("SharedSkills/data-analysis")
                    .join(format!("item-{index}"));
                let record: serde_json::Value =
                    serde_json::from_slice(&fs::read(dest.join(SKILL_GATE_METADATA_FILE)).unwrap())
                        .unwrap();
                assert_eq!(record["custom"]["label"], "保留");
                assert_eq!(record["category_assignment"]["origin"], "manual-list");
                assert_eq!(record["category_assignment"]["slug"], "data-analysis");
                assert_eq!(record["category_assignment"]["mode"], "manual");
            }
        });
    }

    #[test]
    fn category_invalid_metadata_is_preserved_before_a_move_or_restore() {
        with_temp_home(|home| {
            for skill in [
                home.join("SharedSkills/item"),
                home.join(".codex/skills/item"),
                get_bin_root().unwrap().join("item"),
            ] {
                create_skill(&skill);
                let metadata = skill.join(SKILL_GATE_METADATA_FILE);
                fs::write(&metadata, "{").unwrap();
                assert!(install_skill_to_shared_category(
                    skill.to_str().unwrap(),
                    "business-marketing"
                )
                .is_err());
                assert_eq!(fs::read_to_string(metadata).unwrap(), "{");
                assert!(skill.join("SKILL.md").exists());
                assert!(!skill.is_symlink());
                assert!(!home.join("SharedSkills/business-marketing/item").exists());
            }
        });
    }

    #[test]
    #[cfg(unix)]
    fn category_linked_metadata_never_overwrites_a_separate_document() {
        with_temp_home(|home| {
            let skill = home.join("SharedSkills/item");
            create_skill(&skill);
            let note = home.join("other-document.json");
            fs::write(&note, r#"{"owner":"fixture"}"#).unwrap();
            std::os::unix::fs::symlink(&note, skill.join(SKILL_GATE_METADATA_FILE)).unwrap();
            assert!(
                move_shared_skill_to_category(skill.to_str().unwrap(), "creative-media").is_err()
            );
            assert_eq!(fs::read_to_string(&note).unwrap(), r#"{"owner":"fixture"}"#);
            assert!(skill.join(SKILL_GATE_METADATA_FILE).is_symlink());
            assert!(skill.join("SKILL.md").exists());
        });
    }

    #[test]
    fn legacy_skill_hub_sidecar_is_still_read() {
        with_temp_home(|home| {
            let shared_skill = home
                .join("SharedSkills")
                .join("data-analysis")
                .join("legacy-sidecar");

            fs::create_dir_all(shared_skill.parent().unwrap()).unwrap();
            create_skill(&shared_skill);
            fs::write(
                shared_skill.join(LEGACY_SKILL_HUB_METADATA_FILE),
                r#"{"category_assignment":{"mode":"manual","slug":"data-analysis"}}"#,
            )
            .unwrap();
            let shared_canonical = fs::canonicalize(&shared_skill)
                .unwrap()
                .to_string_lossy()
                .to_string();

            let scanned_skill = scan_all_skills()
                .unwrap()
                .into_iter()
                .find(|skill| skill.canonical_path == shared_canonical)
                .expect("missing shared skill with legacy sidecar");

            assert_eq!(
                scanned_skill.category_assignment_mode,
                Some(CategoryAssignmentMode::Manual)
            );
        });
    }

    #[test]
    fn moving_shared_skill_to_new_category_updates_sidecar_and_relinks_agents() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let claude_dir = home.join(".claude").join("skills");
            let antigravity_dir = home.join(".gemini").join("antigravity").join("skills");
            let codex_dir = home.join(".codex").join("skills");

            let shared_skill = shared_dir.join("uncategorized").join("move-me");
            fs::create_dir_all(shared_skill.parent().unwrap()).unwrap();
            fs::create_dir_all(&claude_dir).unwrap();
            fs::create_dir_all(&antigravity_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();

            create_skill(&shared_skill);
            write_skill_gate_metadata(
                &shared_skill,
                &SkillGateMetadata {
                    category_assignment: Some(CategoryAssignment {
                        mode: Some(CategoryAssignmentMode::Auto),
                        slug: Some(String::from("uncategorized")),
                        confidence: Some(0.51),
                        classified_at: Some(String::from("2026-04-08T00:00:00Z")),
                        reason: None,
                        model: None,
                    }),
                },
            )
            .unwrap();

            for linked_path in [
                claude_dir.join("move-me"),
                antigravity_dir.join("move-me"),
                codex_dir.join("move-me"),
            ] {
                symlink_dir(&shared_skill, &linked_path);
            }

            move_shared_skill_to_category(shared_skill.to_string_lossy().as_ref(), "data-analysis")
                .unwrap();

            let moved_skill = shared_dir.join("data-analysis").join("move-me");
            assert!(
                moved_skill.exists(),
                "shared skill should move to the new category"
            );
            assert!(
                !shared_dir.join("uncategorized").join("move-me").exists(),
                "old shared location should be removed"
            );

            let sidecar = fs::read_to_string(moved_skill.join(SKILL_GATE_METADATA_FILE)).unwrap();
            assert!(sidecar.contains("\"manual\""));
            assert!(sidecar.contains("\"data-analysis\""));

            for linked_path in [
                claude_dir.join("move-me"),
                antigravity_dir.join("move-me"),
                codex_dir.join("move-me"),
            ] {
                assert!(
                    linked_path.is_symlink(),
                    "shared agent entry should remain a symlink"
                );
                assert_eq!(
                    fs::canonicalize(&linked_path).unwrap(),
                    fs::canonicalize(&moved_skill).unwrap(),
                    "symlink should be repaired to the moved category path"
                );
            }
        });
    }

    #[test]
    fn scanned_skill_uses_canonical_path_for_symlinked_directories() {
        with_temp_home(|home| {
            let shared_dir = home.join("SharedSkills");
            let codex_dir = home.join(".codex").join("skills");

            fs::create_dir_all(&shared_dir).unwrap();
            fs::create_dir_all(&codex_dir).unwrap();

            let shared_skill = shared_dir.join("versioned-skill");
            create_skill(&shared_skill);

            let codex_link = codex_dir.join("versioned-skill");
            symlink_dir(&shared_skill, &codex_link);

            let skills = scan_all_skills().unwrap();
            let codex_skill = skills
                .iter()
                .find(|skill| skill.agent == "Codex" && skill.name == "versioned-skill")
                .expect("expected Codex skill");
            let canonical_shared_skill = fs::canonicalize(&shared_skill).unwrap();

            assert_eq!(
                codex_skill.canonical_path,
                canonical_shared_skill.to_string_lossy(),
                "symlinked skills should track the real directory for deduped updates"
            );
        });
    }

    #[test]
    fn metadata_is_shared_by_target_but_names_and_categories_belong_to_each_alias() {
        with_temp_home(|home| {
            let source = home.join("SharedSkills/document-processing/actual");
            let link = home.join(".codex/skills/other-name");
            create_skill(&source);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink_dir(&source, &link);
            let mut cache = MetadataCache::new();
            let original = build_skill_info(
                &mut cache,
                &source,
                "actual".into(),
                "Shared Library",
                false,
                Some("document-processing".into()),
            );
            let alias =
                build_skill_info(&mut cache, &link, "other-name".into(), "Codex", true, None);
            assert_eq!(cache.len(), 1);
            assert_eq!(original.canonical_path, alias.canonical_path);
            assert_eq!(original.name, "actual");
            assert_eq!(alias.name, "other-name");
            assert_eq!(original.category.as_deref(), Some("document-processing"));
            assert_eq!(alias.category, None);
            assert!(alias.is_symlink);
            assert_ne!(original.path, alias.path);
        });
    }

    #[test]
    fn refresh_returns_repaired_links_and_observes_later_metadata_edits() {
        with_temp_home(|home| {
            let source = home.join("SharedSkills/document-processing/readable");
            create_skill(&source);
            let first = scan_all_skills().unwrap();
            assert_eq!(first.len(), 5);
            assert_eq!(first.iter().filter(|row| row.is_symlink).count(), 4);
            fs::write(
                source.join("SKILL.md"),
                "---\nname: Document tools\ndescription: Revised\nversion: 2.0\n---\n",
            )
            .unwrap();
            write_category_assignment(
                &source,
                CategoryAssignmentMode::Manual,
                "document-processing",
                None,
                None,
                None,
            )
            .unwrap();
            let second = scan_all_skills().unwrap();
            assert_eq!(second.len(), 5);
            assert!(second.iter().all(|row| row.name == "Document tools"
                && row.description == "Revised"
                && row.version.as_deref() == Some("2.0")
                && row.category_assignment_mode == Some(CategoryAssignmentMode::Manual)));
            assert_eq!(
                first.iter().map(|row| &row.path).collect::<Vec<_>>(),
                second.iter().map(|row| &row.path).collect::<Vec<_>>()
            );
        });
    }

    #[test]
    fn candidate_index_deduplicates_aliases_and_rejects_ambiguous_external_sources() {
        with_temp_home(|home| {
            let shared_root = home.join("SharedSkills");
            let shared = shared_root.join("choice");
            let a = home.join("external/a");
            let b = home.join("external/b");
            for path in [&shared, &a, &b] {
                create_skill(path);
                fs::write(path.join("SKILL.md"), "---\nname: Common title\n---\n").unwrap();
            }
            for (agent, source) in [(".claude", &a), (".cursor", &a), (".codex", &b)] {
                let parent = home.join(agent).join("skills");
                fs::create_dir_all(&parent).unwrap();
                symlink_dir(source, &parent.join("choice"));
            }
            let bin = get_bin_root().unwrap();
            fs::create_dir_all(&bin).unwrap();
            symlink_dir(&shared, &bin.join("choice"));
            let rows = scan_all_skills_raw().unwrap();
            let sources = external_sources_by_name(&rows, &shared_root);
            assert_eq!(sources["Common title"].len(), 2);
            assert_eq!(
                repair_shared_library_sources_from_agent_symlinks(&rows, &shared_root).unwrap(),
                0
            );
            assert!(!shared.is_symlink());
            fs::remove_file(home.join(".codex/skills/choice")).unwrap();
            let rows = scan_all_skills_raw().unwrap();
            assert_eq!(
                external_sources_by_name(&rows, &shared_root)["Common title"].len(),
                1
            );
            assert_eq!(
                repair_shared_library_sources_from_agent_symlinks(&rows, &shared_root).unwrap(),
                1
            );
            assert_eq!(
                fs::canonicalize(&shared).unwrap(),
                fs::canonicalize(&a).unwrap()
            );
        });
    }
}
