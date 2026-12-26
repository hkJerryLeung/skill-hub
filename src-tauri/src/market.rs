use crate::archive;
use crate::scanner;
use crate::settings;
use rayon::prelude::*;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

const CACHE_TTL_SECS: u64 = 3600;
const HEADER_LIMIT: usize = 128 * 1024;

const REQUEST_USER_AGENT: &str = "skill-gate/0.1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteMarketEntry {
    pub source: String,
    pub repo: String,
    pub github_url: String,
    pub skill_id: String,
    pub name: String,
    pub installs: Option<u64>,
    pub summary: Option<String>,
    pub market_url: String,
    pub install_command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedMarket {
    fetched_at: u64,
    entries: Vec<RemoteMarketEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitHubInstallRequest {
    repo: String,
    branch: Option<String>,
    subdir: Option<String>,
}

struct DownloadedRepository {
    repository: archive::Repository,
    branch: String,
}

pub fn fetch_remote_market(
    source: &str,
    force_refresh: bool,
) -> Result<Vec<RemoteMarketEntry>, String> {
    if !force_refresh {
        if let Some(cached) = read_cache(source) {
            return Ok(cached);
        }
    }

    let entries = match source {
        "skills.sh" => {
            let html = fetch_text("https://skills.sh/")?;
            Ok(parse_skills_sh_leaderboard(&html, 24))
        }
        "huggingface" => {
            let html = fetch_text("https://skills.sh/huggingface/skills")?;
            Ok(parse_huggingface_repository_page(&html, 24))
        }
        other => Err(format!("Unsupported market source: {}", other)),
    }?;

    let enriched = enrich_market_entries(entries);
    write_cache(source, &enriched);
    Ok(enriched)
}

pub fn install_skill_from_github(
    github_url: &str,
    target_agent: &str,
    skill_name: Option<&str>,
    market_source: Option<&str>,
    market_url: Option<&str>,
) -> Result<String, String> {
    let request = parse_github_install_request(github_url)?;
    let mut temp = tempfile::Builder::new();
    temp.prefix("skill-gate-import-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp_root = temp
        .tempdir()
        .map_err(|err| format!("Cannot start GitHub import: {err}"))?;
    let download = download_and_extract_repository(&request, temp_root.path())?;
    let skill_dir = resolve_skill_directory(
        &download.repository.root,
        request.subdir.as_deref(),
        skill_name,
    )?;
    download
        .repository
        .restore_links(&skill_dir)
        .map_err(|err| format!("Cannot restore an internal skill link: {err}"))?;
    let recorded_source = build_recorded_source_url(&request, &download, &skill_dir)?;
    upsert_install_metadata(&skill_dir, &recorded_source, market_source, market_url)?;
    scanner::install_skill(skill_dir.to_string_lossy().as_ref(), target_agent)
}

fn fetch_text(url: &str) -> Result<String, String> {
    Client::new()
        .get(url)
        .header("User-Agent", REQUEST_USER_AGENT)
        .send()
        .map_err(|error| format!("Failed to fetch '{}': {}", url, error))?
        .error_for_status()
        .map_err(|error| format!("Failed to fetch '{}': {}", url, error))?
        .text()
        .map_err(|error| format!("Failed to read '{}': {}", url, error))
}

fn parse_skills_sh_leaderboard(html: &str, limit: usize) -> Vec<RemoteMarketEntry> {
    let normalized = html.replace("\\\"", "\"");
    let mut rest = normalized.as_str();
    let mut entries = Vec::new();

    while let Some(source_start) = rest.find("\"source\":\"") {
        rest = &rest[source_start + "\"source\":\"".len()..];
        let Some(source_end) = rest.find('"') else {
            break;
        };
        let source = &rest[..source_end];
        rest = &rest[source_end..];

        let Some(skill_id_start) = rest.find("\"skillId\":\"") else {
            break;
        };
        rest = &rest[skill_id_start + "\"skillId\":\"".len()..];
        let Some(skill_id_end) = rest.find('"') else {
            break;
        };
        let skill_id = &rest[..skill_id_end];
        rest = &rest[skill_id_end..];

        let Some(name_start) = rest.find("\"name\":\"") else {
            break;
        };
        rest = &rest[name_start + "\"name\":\"".len()..];
        let Some(name_end) = rest.find('"') else {
            break;
        };
        let name = &rest[..name_end];
        rest = &rest[name_end..];

        let Some(installs_start) = rest.find("\"installs\":") else {
            break;
        };
        rest = &rest[installs_start + "\"installs\":".len()..];
        let installs_end = rest
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(rest.len());
        let installs = rest[..installs_end].parse::<u64>().ok();
        rest = &rest[installs_end..];

        entries.push(RemoteMarketEntry {
            source: String::from("skills.sh"),
            repo: source.to_string(),
            github_url: format!("https://github.com/{}", source),
            skill_id: skill_id.to_string(),
            name: name.to_string(),
            installs,
            summary: None,
            market_url: market_url_for_skill(source, skill_id),
            install_command: None,
        });

        if entries.len() >= limit {
            break;
        }
    }

    entries
}

fn parse_huggingface_repository_page(html: &str, limit: usize) -> Vec<RemoteMarketEntry> {
    let mut rest = html;
    let mut entries = Vec::new();

    while let Some(link_start) = rest.find("href=\"/huggingface/skills/") {
        rest = &rest[link_start + "href=\"/huggingface/skills/".len()..];
        let Some(link_end) = rest.find('"') else {
            break;
        };
        let skill_id = &rest[..link_end];
        rest = &rest[link_end..];

        let Some(name_start) = rest.find("<h3") else {
            break;
        };
        rest = &rest[name_start..];
        let Some(name_tag_end) = rest.find('>') else {
            break;
        };
        rest = &rest[name_tag_end + 1..];
        let Some(name_end) = rest.find("</h3>") else {
            break;
        };
        let name = rest[..name_end].trim();
        rest = &rest[name_end..];

        let Some(installs_marker) = rest.find("font-mono text-sm text-foreground\">") else {
            break;
        };
        rest = &rest[installs_marker + "font-mono text-sm text-foreground\">".len()..];
        let Some(installs_end) = rest.find('<') else {
            break;
        };
        let installs = rest[..installs_end].trim().parse::<u64>().ok();
        rest = &rest[installs_end..];

        entries.push(RemoteMarketEntry {
            source: String::from("huggingface"),
            repo: String::from("huggingface/skills"),
            github_url: String::from("https://github.com/huggingface/skills"),
            skill_id: skill_id.to_string(),
            name: name.to_string(),
            installs,
            summary: None,
            market_url: market_url_for_skill("huggingface/skills", skill_id),
            install_command: None,
        });

        if entries.len() >= limit {
            break;
        }
    }

    entries
}

fn github_component(encoded: &str) -> Result<String, String> {
    let value = percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .map_err(|_| "GitHub paths must be valid UTF-8")?;
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains(['/', '\\', ':'])
        || value.chars().any(char::is_control)
    {
        return Err("Use a GitHub link to a repository or skill folder".to_string());
    }
    Ok(value.into_owned())
}

fn parse_github_install_request(github_url: &str) -> Result<GitHubInstallRequest, String> {
    let path = github_url
        .trim()
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/')
        .strip_prefix("https://github.com/")
        .ok_or("GitHub URL must start with https://github.com/")?;
    let parts = path
        .split('/')
        .map(github_component)
        .collect::<Result<Vec<_>, _>>()?;
    let [owner, repo, rest @ ..] = parts.as_slice() else {
        return Err("GitHub URL must include owner and repository".into());
    };
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if [owner.as_str(), repo].iter().any(|part| {
        part.is_empty()
            || *part == "."
            || *part == ".."
            || !part
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.'))
    }) {
        return Err("Invalid GitHub owner or repository".into());
    }
    let repo = format!("{owner}/{repo}");
    if rest.is_empty() {
        return Ok(GitHubInstallRequest {
            repo,
            branch: None,
            subdir: None,
        });
    }
    if let [view, branch, folders @ ..] = rest {
        let selected = match view.as_str() {
            "tree" => folders,
            "blob" if folders.last().is_some_and(|name| name == "SKILL.md") => {
                &folders[..folders.len() - 1]
            }
            _ => return Err("Select a repository, a folder or its SKILL.md file on GitHub".into()),
        };
        return Ok(GitHubInstallRequest {
            repo,
            branch: Some(branch.clone()),
            subdir: (!selected.is_empty()).then(|| selected.join("/")),
        });
    }
    Err("Select a repository, a folder or its SKILL.md file on GitHub".into())
}

fn download_and_extract_repository(
    request: &GitHubInstallRequest,
    temp_root: &Path,
) -> Result<DownloadedRepository, String> {
    let client = Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|err| format!("Cannot start GitHub download: {err}"))?;
    let default_branches = ["main", "master"];
    let selected;
    let branches = if let Some(branch) = request.branch.as_deref() {
        selected = [branch];
        selected.as_slice()
    } else {
        default_branches.as_slice()
    };
    for &branch in branches {
        let mut url =
            reqwest::Url::parse("https://codeload.github.com/").map_err(|err| err.to_string())?;
        url.path_segments_mut()
            .map_err(|_| "Cannot build GitHub link")?
            .extend(request.repo.split('/'))
            .extend(["tar.gz", "refs", "heads", branch]);
        let response = client
            .get(url)
            .header("User-Agent", REQUEST_USER_AGENT)
            .send()
            .map_err(|err| format!("GitHub download failed: {err}"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND && request.branch.is_none() {
            continue;
        }
        let response = response
            .error_for_status()
            .map_err(|err| format!("GitHub download failed: {err}"))?;
        if response
            .content_length()
            .is_some_and(|bytes| bytes > archive::DOWNLOAD_LIMIT)
        {
            return Err("Repository archive exceeds 512 MiB".to_string());
        }
        let repository = archive::extract(response, temp_root, request.subdir.as_deref())
            .map_err(|err| format!("Cannot read GitHub archive: {err}"))?;
        return Ok(DownloadedRepository {
            repository,
            branch: branch.to_string(),
        });
    }
    Err(format!(
        "No public main or master branch found for {}. Paste the exact GitHub folder link.",
        request.repo
    ))
}

fn market_url_for_skill(repo: &str, skill_id: &str) -> String {
    format!("https://skills.sh/{}/{}", repo, skill_id)
}

fn enrich_market_entries(entries: Vec<RemoteMarketEntry>) -> Vec<RemoteMarketEntry> {
    entries
        .into_par_iter()
        .map(|entry| {
            let fallback = entry.clone();
            enrich_market_entry(entry).unwrap_or(fallback)
        })
        .collect()
}

fn cache_path(source: &str) -> Option<PathBuf> {
    let root = settings::config_root().ok()?;
    let cache_dir = root.join("cache");
    let filename = format!("market-{}.json", source.replace('/', "-"));
    Some(cache_dir.join(filename))
}

fn read_cache(source: &str) -> Option<Vec<RemoteMarketEntry>> {
    let path = cache_path(source)?;
    let content = fs::read_to_string(&path).ok()?;
    let cached: CachedMarket = serde_json::from_str(&content).ok()?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    if now.saturating_sub(cached.fetched_at) > CACHE_TTL_SECS {
        return None;
    }

    Some(cached.entries)
}

fn write_cache(source: &str, entries: &[RemoteMarketEntry]) {
    let Some(path) = cache_path(source) else {
        return;
    };

    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let cached = CachedMarket {
        fetched_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        entries: entries.to_vec(),
    };

    if let Ok(json) = serde_json::to_string_pretty(&cached) {
        let _ = fs::write(&path, json);
    }
}

fn enrich_market_entry(mut entry: RemoteMarketEntry) -> Result<RemoteMarketEntry, String> {
    let detail_html = fetch_text(&entry.market_url)?;
    let detail = parse_market_detail_page(&detail_html);
    entry.summary = detail.summary;
    entry.install_command = detail.install_command;
    Ok(entry)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MarketDetail {
    summary: Option<String>,
    install_command: Option<String>,
}

fn parse_market_detail_page(html: &str) -> MarketDetail {
    let install_command = extract_between(html, "<code class=\"truncate\">", "</code>")
        .map(|value| {
            strip_html(&value)
                .trim_start_matches('$')
                .trim()
                .to_string()
        })
        .filter(|value| !value.is_empty());

    let summary = extract_summary_block(html)
        .map(|value| strip_html(&value))
        .filter(|value| !value.is_empty());

    MarketDetail {
        summary,
        install_command,
    }
}

fn extract_summary_block(html: &str) -> Option<String> {
    if let Some(summary_start) = html.find("Summary</div>") {
        let after_summary = &html[summary_start..];
        let prose_start = after_summary.find("<div class=\"prose")?;
        let prose_html = &after_summary[prose_start..];
        let paragraph = extract_between(prose_html, "<p>", "</p>")?;
        return Some(paragraph);
    }

    let skill_md_start = html.find("SKILL.md</span>")?;
    let after_skill_md = &html[skill_md_start..];
    let paragraph = extract_between(after_skill_md, "<p>", "</p>")?;
    Some(paragraph)
}

fn extract_between(haystack: &str, start: &str, end: &str) -> Option<String> {
    let start_index = haystack.find(start)? + start.len();
    let remaining = &haystack[start_index..];
    let end_index = remaining.find(end)?;
    Some(remaining[..end_index].to_string())
}

fn strip_html(value: &str) -> String {
    value
        .replace("<strong>", "")
        .replace("</strong>", "")
        .replace("<!-- -->", "")
        .replace("&#x27;", "'")
        .replace("&#x3C;", "<")
        .replace("&#x26;", "&")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .split('<')
        .map(|segment| segment.rsplit('>').next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn build_recorded_source_url(
    request: &GitHubInstallRequest,
    download: &DownloadedRepository,
    skill_dir: &Path,
) -> Result<String, String> {
    let relative = skill_dir
        .strip_prefix(&download.repository.root)
        .map_err(|error| format!("Failed to derive relative skill path: {}", error))?;
    let mut url = reqwest::Url::parse("https://github.com/").map_err(|err| err.to_string())?;
    {
        let mut segments = url.path_segments_mut().map_err(|_| "Invalid GitHub link")?;
        segments
            .extend(request.repo.split('/'))
            .push("tree")
            .push(&download.branch);
        for part in relative.iter() {
            segments.push(part.to_str().ok_or("The skill path is not valid UTF-8")?);
        }
    }
    Ok(url.into())
}

fn quote_frontmatter_value(value: &str) -> String {
    serde_json::to_string(value).expect("string serialization")
}

fn upsert_install_metadata(
    skill_dir: &Path,
    source_url: &str,
    market_source: Option<&str>,
    market_url: Option<&str>,
) -> Result<(), String> {
    let skill_md_path = skill_dir.join("SKILL.md");
    // Only the frontmatter changes. Read a few extra bytes so a delimiter
    // at the boundary cannot be confused with the start of a longer line.
    let content = scanner::read_text_prefix(&skill_md_path, HEADER_LIMIT + 4)
        .ok_or("Expected a readable UTF-8 SKILL.md file")?;
    let (mut frontmatter, body) = split_frontmatter(&content);
    let original = content.trim_start_matches('\u{feff}');
    let starts_with_header = original
        .lines()
        .next()
        .is_some_and(|line| line.trim_end() == "---");
    if starts_with_header && (body == original || content.len() - body.len() > HEADER_LIMIT) {
        return Err("Expected a closing SKILL.md frontmatter delimiter within 128 KiB".into());
    }
    upsert_frontmatter_key(
        &mut frontmatter,
        "source",
        &quote_frontmatter_value(source_url),
    );
    if let Some(value) = market_source.filter(|value| !value.trim().is_empty()) {
        upsert_frontmatter_key(
            &mut frontmatter,
            "source_market",
            &quote_frontmatter_value(value.trim()),
        );
    }
    if let Some(value) = market_url.filter(|value| !value.trim().is_empty()) {
        upsert_frontmatter_key(
            &mut frontmatter,
            "source_market_url",
            &quote_frontmatter_value(value.trim()),
        );
    }

    let newline = if content
        .split_once('\n')
        .is_some_and(|(first, _)| first.ends_with('\r'))
    {
        "\r\n"
    } else {
        "\n"
    };
    let mut output = String::new();
    if content.starts_with('\u{feff}') {
        output.push('\u{feff}');
    }
    output.push_str("---");
    output.push_str(newline);
    for line in &frontmatter {
        output.push_str(line);
        output.push_str(newline);
    }
    output.push_str("---");
    output.push_str(newline);
    let body_offset = content.len() - body.len();
    rewrite_downloaded_instructions(&skill_md_path, body_offset as u64, &output)
        .map_err(|error| format!("Cannot record the install source in SKILL.md: {error}"))
}

fn rewrite_downloaded_instructions(path: &Path, body_offset: u64, header: &str) -> io::Result<()> {
    let mut original = fs::File::open(path)?;
    let permissions = original.metadata()?.permissions();
    original.seek(SeekFrom::Start(body_offset))?;
    let mut staged =
        tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    staged.write_all(header.as_bytes())?;
    // Validate the entire body without holding a second copy in memory. A
    // partial Unicode character is carried to the beginning of the next read.
    let mut buffer = [0; 64 * 1024];
    let mut carry = 0;
    loop {
        let n = original.read(&mut buffer[carry..])?;
        if n == 0 && carry == 0 {
            break;
        }
        let end = n + carry;
        let valid = match std::str::from_utf8(&buffer[..end]) {
            Ok(_) => end,
            Err(error) if n > 0 && error.error_len().is_none() => error.valid_up_to(),
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
        };
        staged.write_all(&buffer[..valid])?;
        buffer.copy_within(valid..end, 0);
        carry = end - valid;
    }
    drop(original);
    staged.as_file().set_permissions(permissions)?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn split_frontmatter(content: &str) -> (Vec<String>, &str) {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines = content.split_inclusive('\n');
    let header = lines.next().unwrap_or_default();
    if header.trim_end() == "---" {
        let mut offset = header.len();
        let mut meta = Vec::new();
        for line in lines {
            offset += line.len();
            if line.trim_end() == "---" {
                return (meta, &content[offset..]);
            }
            meta.push(line.trim_end_matches(['\r', '\n']).to_string());
        }
    }
    (Vec::new(), content)
}

fn upsert_frontmatter_key(lines: &mut Vec<String>, key: &str, value: &str) {
    // Do not replace a nested key, for example metadata.source.
    let prefix = format!("{key}:");
    let mut replaced = false;
    let mut remove_continuation = false;
    lines.retain_mut(|line| {
        if remove_continuation {
            if line.trim().is_empty() {
                return true;
            }
            if line.starts_with(char::is_whitespace) {
                return false;
            }
            remove_continuation = false;
        }
        if !line.starts_with(&prefix) {
            return true;
        }
        let previous = line[prefix.len()..].trim_start();
        remove_continuation = previous.is_empty() || previous.starts_with(['|', '>']);
        if replaced {
            return false;
        }
        *line = format!("{key}: {value}");
        replaced = true;
        true
    });
    if !replaced {
        lines.push(format!("{key}: {value}"));
    }
}

fn unique_match<'a>(
    mut matches: impl Iterator<Item = &'a PathBuf>,
) -> Result<Option<PathBuf>, String> {
    let first = matches.next();
    if matches.next().is_some() {
        return Err("Several skills match that name. Paste the exact GitHub folder link.".into());
    }
    Ok(first.cloned())
}

fn resolve_skill_directory(
    repo_root: &Path,
    subdir: Option<&str>,
    skill_name: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(relative_subdir) = subdir {
        let candidate = repo_root.join(relative_subdir);
        if candidate.join("SKILL.md").is_file() {
            return Ok(candidate);
        }
        return Err(format!(
            "The GitHub link points to '{}', but it is not a skill folder",
            relative_subdir
        ));
    }

    let hint = skill_name.map(str::trim).filter(|hint| !hint.is_empty());
    if hint.is_none() && repo_root.join("SKILL.md").is_file() {
        return Ok(repo_root.to_path_buf());
    }
    let mut skill_dirs = collect_skill_directories(repo_root);
    if let Some(name) = hint {
        let same_folder = |path: &&PathBuf| path.file_name() == Some(std::ffi::OsStr::new(name));
        if let Some(path) = unique_match(
            skill_dirs
                .iter()
                .filter(same_folder)
                .filter(|path| path.strip_prefix(repo_root).is_ok_and(is_under_skills_dir)),
        )? {
            return Ok(path);
        }
        if let Some(path) = unique_match(skill_dirs.iter().filter(same_folder))? {
            return Ok(path);
        }
        if let Some(path) = unique_match(
            skill_dirs
                .iter()
                .filter(|path| read_skill_name(path).as_deref() == Some(name)),
        )? {
            return Ok(path);
        }
        return Err(format!(
            "Could not find a skill named '{name}' in this repository"
        ));
    }

    match skill_dirs.len() {
        0 => Err(String::from("No SKILL.md folders were found in this repository")),
        1 => Ok(skill_dirs.remove(0)),
        _ => Err(String::from(
            "This repository contains multiple skills. Use a GitHub tree URL or provide a skill name.",
        )),
    }
}

fn collect_skill_directories(root: &Path) -> Vec<PathBuf> {
    WalkDir::new(root)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && entry.file_name() == "SKILL.md")
        .filter_map(|entry| entry.path().parent().map(Path::to_path_buf))
        .collect()
}

fn is_under_skills_dir(path: &Path) -> bool {
    path.components().any(|component| match component {
        Component::Normal(value) => value == "skills",
        _ => false,
    })
}

fn read_skill_name(path: &Path) -> Option<String> {
    let content = scanner::read_text_prefix(&path.join("SKILL.md"), HEADER_LIMIT)?;
    let (metadata, _) = split_frontmatter(&content);
    metadata.iter().find_map(|line| {
        let raw = line.strip_prefix("name:")?.trim();
        Some(raw.trim_matches(['\'', '"']).to_string())
    })
}

#[cfg(test)]
fn temp_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "skill-gate-market-{}-{}",
        label,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_recognizes_a_shared_link_to_skill_md_and_the_recorded_root_url() {
        let link = "https://github.com/example/demo/blob/main/skills/%E5%AD%97%E5%B9%95%20Tool/SKILL.md?plain=1#L3";
        let request = parse_github_install_request(link).unwrap();
        assert_eq!(request.subdir.as_deref(), Some("skills/字幕 Tool"));
        assert_eq!(request.branch.as_deref(), Some("main"));
        let root =
            parse_github_install_request("https://github.com/example/demo/tree/master").unwrap();
        assert_eq!(root.branch.as_deref(), Some("master"));
        assert_eq!(root.subdir, None);
        assert_eq!(
            parse_github_install_request("https://github.com/example/demo.git?tab=readme")
                .unwrap()
                .repo,
            "example/demo"
        );
    }

    #[test]
    fn market_requires_an_explicit_selection_when_the_best_matches_are_ambiguous() {
        let root = temp_dir("disambiguate");
        for dir in ["first/skills/demo", "second/skills/demo"] {
            let folder = root.join(dir);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("SKILL.md"), "fixture").unwrap();
        }
        assert!(resolve_skill_directory(&root, None, Some("demo")).is_err());
        assert_eq!(
            resolve_skill_directory(&root, Some("second/skills/demo"), None).unwrap(),
            root.join("second/skills/demo")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn market_hint_is_respected_when_the_repository_also_has_a_root_skill() {
        let root = temp_dir("choose-subskill");
        let nested = root.join("skills/subskill");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("SKILL.md"), "---\nname: parent\n---\nParent").unwrap();
        fs::write(nested.join("SKILL.md"), "---\nname: child\n---\nChild").unwrap();
        assert_eq!(resolve_skill_directory(&root, None, None).unwrap(), root);
        assert_eq!(
            resolve_skill_directory(&root, None, Some("child")).unwrap(),
            nested
        );
        assert_eq!(
            resolve_skill_directory(&root, None, Some("subskill")).unwrap(),
            nested
        );
        assert!(resolve_skill_directory(&root, None, Some("unknown")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn market_preserves_existing_crlf_frontmatter_and_nested_source_labels() {
        let root = temp_dir("crlf");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("SKILL.md");
        fs::write(&path, "\u{feff}---\r\nname: example\r\nmetadata:\r\n  source: kept\r\nsource: old\r\n---\r\nBody\r\n").unwrap();
        for _ in 0..2 {
            upsert_install_metadata(&root, "https://github.com/example/demo", None, None).unwrap();
        }
        let installed = fs::read_to_string(&path).unwrap();
        assert_eq!(installed.matches("---").count(), 2);
        assert!(installed.contains("  source: kept"));
        assert!(!installed.contains("source: old"));
        assert!(installed.ends_with("Body\r\n"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn market_replaces_multiline_source_values_without_changing_private_metadata() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("SKILL.md");
        let initial = "---\nsource: |-\n  old repo\n  old branch\nmeta:\n  source: keep\nsource: duplicate\nname: 影片\n---\nOriginal\n";
        fs::write(&path, initial).unwrap();
        upsert_install_metadata(root.path(), "next", None, None).unwrap();
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "---\nsource: \"next\"\nmeta:\n  source: keep\nname: 影片\n---\nOriginal\n"
        );
    }

    #[test]
    fn market_keeps_large_unicode_bodies_complete_including_a_partial_buffer_character() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("SKILL.md");
        for prefix in ["", "\u{feff}", "---\nname: Test\n---\n"] {
            let body = "🖥字".repeat(70_000);
            fs::write(&path, format!("{prefix}{body}")).unwrap();
            upsert_install_metadata(root.path(), "next", None, None).unwrap();
            let output = fs::read_to_string(&path).unwrap();
            assert_eq!(split_frontmatter(&output).1, body);
            assert_eq!(output.starts_with('\u{feff}'), prefix == "\u{feff}");
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn market_declines_unreadable_or_incomplete_headers_without_rewriting_the_source() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("SKILL.md");
        let huge = format!("---\ndescription: {}\n---\nBody", "字".repeat(50_000));
        let mut corrupt = "OK".repeat(125_000).into_bytes();
        corrupt.push(0xff);
        for input in [huge.into_bytes(), corrupt] {
            fs::write(&path, &input).unwrap();
            assert!(upsert_install_metadata(root.path(), "next", None, None).is_err());
            assert_eq!(fs::read(&path).unwrap(), input);
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn market_parse_github_root_url() {
        let parsed = parse_github_install_request("https://github.com/huggingface/skills")
            .expect("should parse repo root url");

        assert_eq!(
            parsed,
            GitHubInstallRequest {
                repo: String::from("huggingface/skills"),
                branch: None,
                subdir: None,
            }
        );
    }

    #[test]
    fn market_parse_github_tree_url() {
        let parsed = parse_github_install_request(
            "https://github.com/huggingface/skills/tree/main/skills/hf-cli",
        )
        .expect("should parse repo tree url");

        assert_eq!(
            parsed,
            GitHubInstallRequest {
                repo: String::from("huggingface/skills"),
                branch: Some(String::from("main")),
                subdir: Some(String::from("skills/hf-cli")),
            }
        );
    }

    #[test]
    fn market_resolve_explicit_subdir() {
        let root = temp_dir("explicit");
        let skill_dir = root.join("skills").join("hf-cli");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "# hf-cli").unwrap();

        let resolved = resolve_skill_directory(&root, Some("skills/hf-cli"), None)
            .expect("should resolve explicit subdir");

        assert_eq!(resolved, skill_dir);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn market_resolve_named_skill_recursively() {
        let root = temp_dir("named");
        let skill_dir = root.join("packages").join("prompt-engineering");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: prompt-engineering\ndescription: test\n---\n",
        )
        .unwrap();

        let resolved = resolve_skill_directory(&root, None, Some("prompt-engineering"))
            .expect("should resolve recursive named skill");

        assert_eq!(resolved, skill_dir);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn market_upserts_source_metadata_into_frontmatter() {
        let root = temp_dir("metadata");
        let skill_dir = root.join("skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo\ndescription: test\n---\nbody\n",
        )
        .unwrap();

        upsert_install_metadata(
            &skill_dir,
            "https://github.com/example/skills/tree/main/skills/demo",
            Some("skills.sh"),
            Some("https://skills.sh/example/skills/demo"),
        )
        .expect("should write source metadata");

        let content = fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert!(
            content.contains("source: \"https://github.com/example/skills/tree/main/skills/demo\"")
        );
        assert!(content.contains("source_market: \"skills.sh\""));
        assert!(content.contains("source_market_url: \"https://skills.sh/example/skills/demo\""));
        let _ = fs::remove_dir_all(root);
    }
}
