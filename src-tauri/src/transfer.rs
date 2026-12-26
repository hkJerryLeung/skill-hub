//! Keep unfinished copies out of scans and retain the original until a
//! replacement is ready. All staging and final renames use the same volume.
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn vacant(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
        Ok(_) => Err(io::Error::new(
            ErrorKind::AlreadyExists,
            format!("Already exists: {}", path.display()),
        )),
    }
}

struct Stage(PathBuf);

impl Stage {
    fn beside(dest: &Path) -> io::Result<Self> {
        let parent = dest.parent().ok_or(ErrorKind::InvalidInput)?;
        fs::create_dir_all(parent)?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for _ in 0..1000 {
            let index = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
            let dir = parent.join(format!(".pending.skill-gate-migrate-{index}"));
            match builder.create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "No unused staging directory",
        ))
    }

    fn ready(&self) -> PathBuf {
        self.0.join("ready")
    }
}

fn remove_entry(path: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if kind.is_symlink_dir() {
            return fs::remove_dir(path);
        }
    }
    if kind.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

pub(crate) fn remove_link(path: &Path, expected: &Path) -> Result<(), String> {
    if fs::read_link(path).as_deref().ok() != Some(expected) {
        return Err(format!("Registration changed: {}", path.display()));
    }
    #[cfg(windows)]
    let result = fs::remove_dir(path);
    #[cfg(not(windows))]
    let result = fs::remove_file(path);
    result.map_err(|err| format!("Cannot remove link '{}': {err}", path.display()))
}

impl Drop for Stage {
    fn drop(&mut self) {
        // Only discard our own unfinished work. A failed rollback may have
        // left the user's original in "previous". Never recursively erase it.
        let _ = remove_entry(&self.ready());
        let _ = fs::remove_dir(&self.0);
    }
}

fn displace(
    dest: &Path,
    previous: &Path,
    install: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    vacant(previous).map_err(|err| err.to_string())?;
    fs::rename(dest, previous)
        .map_err(|err| format!("Cannot move '{}' aside: {err}", dest.display()))?;
    if let Err(err) = install() {
        if let Err(undo) = vacant(dest).and_then(|_| fs::rename(previous, dest)) {
            return Err(format!(
                "{err}. Original retained at '{}': {undo}",
                previous.display()
            ));
        }
        return Err(err);
    }
    Ok(())
}

pub(crate) fn replace_entry(
    dest: &Path,
    backup: Option<&Path>,
    prepare: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let before = fs::symlink_metadata(dest).map_err(|err| err.to_string())?;
    let expected_link = before
        .is_symlink()
        .then(|| fs::read_link(dest))
        .transpose()
        .map_err(|err| err.to_string())?;
    let stage = Stage::beside(dest).map_err(|err| err.to_string())?;
    let ready = stage.ready();
    prepare(&ready)?;
    let after = fs::symlink_metadata(dest).map_err(|err| err.to_string())?;
    if before.file_type() != after.file_type() || expected_link != fs::read_link(dest).ok() {
        return Err(format!(
            "Registration changed during preparation: {}",
            dest.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (before.dev(), before.ino()) != (after.dev(), after.ino()) {
            return Err(format!(
                "Source changed during preparation: {}",
                dest.display()
            ));
        }
    }
    let temporary = stage.0.join("previous");
    let previous = backup.unwrap_or(&temporary);
    displace(dest, previous, || {
        vacant(dest)
            .and_then(|_| fs::rename(&ready, dest))
            .map_err(|err| format!("Cannot install replacement at '{}': {err}", dest.display()))
    })?;
    if backup.is_none() {
        remove_entry(previous).map_err(|err| {
            format!(
                "Replaced '{}'. Prior entry retained at '{}': {err}",
                dest.display(),
                previous.display()
            )
        })?;
    }
    Ok(())
}

/// Move a directory without merging two installations. Only a volume
/// boundary calls for a copy. Permission and path errors are final.
pub(crate) fn move_directory(source: &Path, dest: &Path) -> Result<(), String> {
    if !fs::symlink_metadata(source).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(format!("Not a local skill directory: {}", source.display()));
    }
    vacant(dest).map_err(|err| err.to_string())?;
    match fs::rename(source, dest) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::CrossesDevices => {
            copy_dir_recursive(source, dest)
                .map_err(|err| format!("Cannot copy skill to '{}': {err}", dest.display()))?;
            fs::remove_dir_all(source).map_err(|err| {
                format!(
                    "Copied to '{}', but could not remove the original '{}': {err}",
                    dest.display(),
                    source.display()
                )
            })
        }
        Err(err) => Err(format!(
            "Cannot move '{}' to '{}': {err}",
            source.display(),
            dest.display()
        )),
    }
}

/// Replace an agent link with the library's actual directory. The source
/// must never be put in a staging path that Drop is allowed to clean.
pub(crate) fn detach_directory(source: &Path, link: &Path) -> Result<(), String> {
    let stage = Stage::beside(link).map_err(|err| err.to_string())?;
    let previous = stage.0.join("previous");
    let target = fs::read_link(link).map_err(|err| err.to_string())?;
    let real = fs::canonicalize(source).map_err(|err| err.to_string())?;
    if fs::canonicalize(link).as_ref().ok() != Some(&real) {
        return Err(format!("Registration changed: {}", link.display()));
    }
    displace(link, &previous, || move_directory(source, link))?;
    remove_link(&previous, &target)
}

/// Create the new link first, before touching the user's local folder.
/// If a final rename fails, move the folder back only if its slot is free.
pub(crate) fn share_directory(
    source: &Path,
    dest: &Path,
    prepare_link: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let stage = Stage::beside(source).map_err(|err| err.to_string())?;
    let ready = stage.ready();
    prepare_link(&ready)?;
    if fs::read_link(&ready).as_deref().ok() != Some(dest) {
        return Err("Failed to prepare the shared link".to_string());
    }
    vacant(dest).map_err(|err| err.to_string())?;
    match fs::rename(source, dest) {
        Ok(()) => {
            if let Err(err) = vacant(source).and_then(|_| fs::rename(ready, source)) {
                if let Err(undo) = vacant(source).and_then(|_| fs::rename(dest, source)) {
                    return Err(format!(
                        "Cannot install link: {err}. Original retained at '{}': {undo}",
                        dest.display()
                    ));
                }
                return Err(format!("Cannot install shared link: {err}"));
            }
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::CrossesDevices => {
            replace_entry(source, None, |replacement| {
                copy_dir_recursive(source, dest).map_err(|err| err.to_string())?;
                fs::rename(ready, replacement).map_err(|err| err.to_string())
            })
        }
        Err(err) => Err(format!(
            "Cannot move '{}' into Shared Library: {err}",
            source.display()
        )),
    }
}

fn copy_link(root: &Path, src: &Path, dst: &Path) -> io::Result<()> {
    // An internal reference can be preserved without following it during
    // recursion. An offline or external reference needs an owner decision.
    let target = fs::canonicalize(src)?;
    link_inside_tree(root, src, &target, dst)
}

pub(crate) fn link_inside_tree(
    root: &Path,
    src: &Path,
    target: &Path,
    dst: &Path,
) -> io::Result<()> {
    let inside = target.strip_prefix(root).map_err(|_| {
        io::Error::new(
            ErrorKind::InvalidInput,
            format!("Cannot import a link outside this skill: {}", src.display()),
        )
    })?;
    let parent = src
        .parent()
        .and_then(|path| path.strip_prefix(root).ok())
        .ok_or(ErrorKind::InvalidInput)?;
    let mut relative = PathBuf::from(".");
    for _ in parent.components() {
        relative.push("..");
    }
    relative.push(inside);

    #[cfg(unix)]
    std::os::unix::fs::symlink(&relative, dst)?;
    #[cfg(windows)]
    if target.is_dir() {
        std::os::windows::fs::symlink_dir(&relative, dst)?;
    } else {
        std::os::windows::fs::symlink_file(&relative, dst)?;
    }
    Ok(())
}

fn copy_tree(root: &Path, src: &Path, dest: &Path) -> io::Result<()> {
    fs::create_dir(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            copy_link(root, &from, &to)?;
        } else if kind.is_dir() {
            copy_tree(root, &from, &to)?;
        } else if kind.is_file() {
            fs::copy(&from, &to)?;
        } else {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("Unsupported entry in skill: {}", from.display()),
            ));
        }
    }
    fs::set_permissions(dest, fs::metadata(src)?.permissions())
}

pub(crate) fn copy_dir_recursive(src: &Path, dest: &Path) -> io::Result<()> {
    vacant(dest)?;
    let root = fs::canonicalize(src)?;
    let parent = dest.parent().ok_or(ErrorKind::InvalidInput)?;
    let nearest = parent
        .ancestors()
        .find(|path| path.exists())
        .ok_or(ErrorKind::NotFound)?;
    if fs::canonicalize(nearest)?.starts_with(&root) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Cannot copy a skill into itself",
        ));
    }
    let stage = Stage::beside(dest)?;
    let ready = stage.ready();
    copy_tree(&root, &root, &ready)?;
    vacant(dest)?;
    fs::rename(ready, dest)
}
