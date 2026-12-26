//! Stage a GitHub archive in one pass. A folder link needs only that
//! subtree on disk, even when other folders contain large media files.
use crate::transfer;
use flate2::read::GzDecoder;
use std::fs;
use std::io::{self, BufReader, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

pub(crate) const DOWNLOAD_LIMIT: u64 = 512 * 1024 * 1024;
const EXPANDED_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const ENTRY_LIMIT: usize = 100_000;

pub(crate) struct Repository {
    pub root: PathBuf,
    links: Vec<(PathBuf, PathBuf)>,
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, reason)
}

impl Repository {
    /// Wait until selection is final. Archive links never participate in
    /// extraction or in deciding which SKILL.md the user wanted.
    pub fn restore_links(&self, skill: &Path) -> io::Result<()> {
        let root = fs::canonicalize(skill)?;
        for (path, target) in &self.links {
            if !path.starts_with(skill) {
                continue;
            }
            if target.is_absolute() {
                return Err(invalid(
                    "Expected a relative link inside the selected skill",
                ));
            }
            let parent = fs::canonicalize(path.parent().ok_or(ErrorKind::InvalidInput)?)?;
            let source = parent.join(path.file_name().ok_or(ErrorKind::InvalidInput)?);
            let resolved = fs::canonicalize(parent.join(target))?;
            transfer::link_inside_tree(&root, &source, &resolved, &source)?;
        }
        Ok(())
    }
}

pub(crate) fn extract(
    reader: impl Read,
    output: &Path,
    folder: Option<&str>,
) -> io::Result<Repository> {
    let mut compressed = reader.take(DOWNLOAD_LIMIT + 1);
    let input = BufReader::with_capacity(128 * 1024, &mut compressed);
    let mut stream = GzDecoder::new(input).take(EXPANDED_LIMIT + 1);
    let repository = unpack(&mut stream, output, folder)?;
    // tar ends before the gzip trailer. Read to EOF so a bad checksum or
    // interrupted response cannot result in a seemingly complete install.
    io::copy(&mut stream, &mut io::sink())?;
    if stream.limit() == 0 || compressed.limit() == 0 {
        return Err(invalid(
            "Repository exceeds 512 MiB compressed or 2 GiB expanded",
        ));
    }
    Ok(repository)
}

fn unpack(reader: impl Read, output: &Path, folder: Option<&str>) -> io::Result<Repository> {
    let mut contents = tar::Archive::new(reader);
    let mut links = Vec::new();
    let mut root = None;
    for (index, item) in contents.entries()?.enumerate() {
        if index >= ENTRY_LIMIT {
            return Err(invalid("Repository has more than 100,000 entries"));
        }
        let mut item = item?;
        let kind = item.header().entry_type();
        if kind.is_pax_global_extensions() {
            continue;
        }
        let path = item.path()?.into_owned();
        if !path.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(invalid("Expected a relative repository entry"));
        }
        let mut parts = path.components();
        let first = parts
            .next()
            .ok_or_else(|| invalid("Missing repository folder"))?;
        let repository = root.get_or_insert_with(|| output.join(first));
        if repository.file_name() != Some(first.as_os_str()) {
            return Err(invalid("Expected a single repository folder"));
        }
        let relative = parts.as_path();
        if folder.is_some_and(|selected| !relative.starts_with(selected)) {
            continue;
        }
        let dest = repository.join(relative);
        if kind.is_dir() {
            fs::create_dir_all(&dest)?;
            continue;
        }
        if relative.as_os_str().is_empty() {
            return Err(invalid("Expected a directory at the repository root"));
        }
        fs::create_dir_all(dest.parent().ok_or(ErrorKind::InvalidInput)?)?;
        if kind.is_symlink() {
            let target = item
                .link_name()?
                .ok_or_else(|| invalid("Missing link target"))?;
            links.push((dest, target.into_owned()));
            continue;
        }
        if !kind.is_file() {
            return Err(invalid(
                "Unsupported entry in the selected repository folder",
            ));
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if item.header().mode()? & 0o111 != 0 {
                0o755
            } else {
                0o644
            });
        }
        let mut file = options.open(dest)?;
        if io::copy(&mut item, &mut file)? != item.size() {
            return Err(invalid("Incomplete file in the repository archive"));
        }
    }
    let root = root.ok_or_else(|| invalid("Empty repository archive"))?;
    Ok(Repository { root, links })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};

    fn fixture(paths: &[&str], link: Option<(&str, &str)>) -> Vec<u8> {
        let gzip = GzEncoder::new(Vec::new(), Compression::fast());
        let mut tar = tar::Builder::new(gzip);
        for path in paths {
            let mut header = tar::Header::new_gnu();
            header.set_size(4);
            header.set_mode(if path.ends_with(".sh") { 0o755 } else { 0o644 });
            tar.append_data(&mut header, path, &b"demo"[..]).unwrap();
        }
        if let Some((path, target)) = link {
            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_mode(0o777);
            tar.append_link(&mut header, path, target).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn exact_folder_and_its_executable_survive_selection() {
        let temp = tempfile::tempdir().unwrap();
        let bytes = fixture(
            &[
                "repo-main/skills/字幕 Tool/SKILL.md",
                "repo-main/skills/字幕 Tool/run.sh",
                "repo-main/skills/字幕 Tool Kit/SKILL.md",
                "repo-main/demos/unrelated.mov",
            ],
            Some(("repo-main/skills/字幕 Tool/scripts/run", "../run.sh")),
        );
        let repo = extract(&bytes[..], temp.path(), Some("skills/字幕 Tool")).unwrap();
        let chosen = repo.root.join("skills/字幕 Tool");
        assert_eq!(fs::read(chosen.join("SKILL.md")).unwrap(), b"demo");
        assert!(!repo.root.join("skills/字幕 Tool Kit").exists());
        assert!(!repo.root.join("demos").exists());
        assert!(!chosen.join("scripts/run").is_symlink());
        repo.restore_links(&chosen).unwrap();
        let installed = temp.path().join("moved");
        fs::rename(chosen, &installed).unwrap();
        assert_eq!(fs::read(installed.join("scripts/run")).unwrap(), b"demo");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(installed.join("run.sh"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o100,
                0
            );
        }
    }

    #[test]
    fn broken_gzip_trailers_never_count_as_complete_installs() {
        let mut bytes = fixture(&["repo-main/SKILL.md"], None);
        let end = bytes.len();
        assert!(extract(&bytes[..end - 3], tempfile::tempdir().unwrap().path(), None).is_err());
        bytes[end - 8] ^= 1;
        assert!(extract(&bytes[..], tempfile::tempdir().unwrap().path(), None).is_err());
    }

    #[test]
    fn reject_empty_multiple_roots_and_colliding_files() {
        for paths in [
            vec![],
            vec!["first/SKILL.md", "other/SKILL.md"],
            vec!["repo/SKILL.md", "repo/SKILL.md"],
        ] {
            let temp = tempfile::tempdir().unwrap();
            let bytes = fixture(&paths, None);
            assert!(extract(&bytes[..], temp.path(), None).is_err());
        }
    }

    #[test]
    fn selected_skill_cannot_depend_on_an_uninstalled_sibling() {
        let temp = tempfile::tempdir().unwrap();
        let bytes = fixture(
            &["root/one/SKILL.md", "root/two/asset.txt"],
            Some(("root/one/asset.txt", "../two/asset.txt")),
        );
        let repo = extract(&bytes[..], temp.path(), None).unwrap();
        let chosen = repo.root.join("one");
        assert!(repo.restore_links(&chosen).is_err());
        assert!(!chosen.join("asset.txt").is_symlink());
        assert_eq!(fs::read(repo.root.join("two/asset.txt")).unwrap(), b"demo");
    }
}
