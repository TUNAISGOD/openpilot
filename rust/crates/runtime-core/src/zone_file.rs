//! Validate a TZif file before any privileged copy into /data/etc.
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub fn resolve(root: &Path, name: &Path) -> Option<PathBuf> {
    if name.as_os_str().is_empty() || !name.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    let zone = root.join(name).canonicalize().ok()?;
    if !zone.starts_with(root.canonicalize().ok()?) || !zone.is_file() {
        return None;
    }
    let mut magic = [0; 4];
    fs::File::open(&zone).ok()?.read_exact(&mut magic).ok()?;
    (magic == *b"TZif").then_some(zone)
}

// Each writer stages in the root-owned destination directory, then renames.
pub fn staging(localtime: &Path) -> PathBuf {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    localtime.with_file_name(format!(
        ".localtime-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restrict_zone_sources() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("zones");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("UTC"), b"TZif2").unwrap();
        fs::write(root.join("bad"), b"not a zone").unwrap();
        fs::write(dir.path().join("foreign"), b"TZif").unwrap();
        std::os::unix::fs::symlink("../foreign", root.join("link")).unwrap();
        assert!(resolve(&root, Path::new("UTC")).is_some());
        for name in ["", "bad", "link", "../foreign", "/etc/passwd", "missing"] {
            assert!(resolve(&root, Path::new(name)).is_none());
        }
        assert_ne!(staging(&root), staging(&root));
    }
}
