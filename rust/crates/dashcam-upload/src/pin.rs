use crate::{
    catalog::{safe_segment, size_label, SourceFile, PIN_SEGMENT_LIMIT, QCAMERA_NAMES, RLOG_NAMES},
    Error,
};
use rustix::fs::{self, Dir, Mode, OFlags};
use std::{
    collections::HashSet,
    fs::File,
    io,
    os::{fd::OwnedFd, unix::fs::MetadataExt},
    path::Path,
};

pub(crate) type Manifest = Vec<(String, Vec<SourceFile>)>;

// Keep the checked descriptors through all retries. A path re-opened by the
// transport could point at a different recording, even with the same filename.
pub(crate) struct Opened {
    folder: OwnedFd,
    pub(crate) summary: Vec<SourceFile>,
    pub(crate) files: Vec<(File, u64)>,
}

fn incomplete(segment: &str, reason: &str) -> Error {
    Error::Http {
        status: 409,
        text: format!("{segment}: {reason}"),
    }
}

impl Opened {
    pub(crate) fn check_unlocked(&self) -> io::Result<()> {
        for entry in Dir::read_from(&self.folder)? {
            if entry?.file_name().to_bytes().ends_with(b".lock") {
                return Err(io::Error::other("segment is still recording"));
            }
        }
        Ok(())
    }

    fn open(root: &Path, segment: &str) -> Result<Self, Error> {
        if safe_segment(segment)? != segment
            || segment.len() > 128
            || !segment.as_bytes()[0].is_ascii_alphanumeric()
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.|-".contains(&byte))
        {
            return Err(Error::Http {
                status: 400,
                text: "bad segment".into(),
            });
        }
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let dir_flags = flags | OFlags::DIRECTORY;
        let root = fs::open(root, dir_flags, Mode::empty())
            .map_err(|_| incomplete(segment, "recordings unavailable"))?;
        let folder = fs::openat(root, segment, dir_flags, Mode::empty())
            .map_err(|_| incomplete(segment, "segment unavailable"))?;
        let mut opened = Self {
            folder,
            summary: Vec::new(),
            files: Vec::new(),
        };
        for (kind, names, required) in [
            ("fcamera", &["fcamera.hevc"][..], true),
            ("ecamera", &["ecamera.hevc"][..], false),
            ("qcamera", QCAMERA_NAMES, true),
            ("rlog", RLOG_NAMES, true),
        ] {
            let before = opened.files.len();
            for &name in names {
                let invalid = || incomplete(segment, &format!("unsafe or unreadable {name}"));
                let file = match fs::openat(
                    &opened.folder,
                    name,
                    flags | OFlags::NONBLOCK,
                    Mode::empty(),
                ) {
                    Ok(fd) => File::from(fd),
                    Err(rustix::io::Errno::NOENT) => continue,
                    Err(_) => return Err(invalid()),
                };
                let meta = file.metadata().map_err(|_| invalid())?;
                if !meta.is_file() || meta.nlink() != 1 {
                    return Err(invalid());
                }
                if meta.len() == 0 {
                    continue;
                }
                opened.summary.push(SourceFile {
                    kind: kind.into(),
                    name: name.into(),
                    size: meta.len(),
                    size_label: size_label(meta.len()),
                });
                opened.files.push((file, meta.len()));
                break;
            }
            if required && opened.files.len() == before {
                return Err(incomplete(segment, &format!("missing or empty {kind}")));
            }
        }
        opened
            .check_unlocked()
            .map_err(|_| incomplete(segment, "segment is still recording or unavailable"))?;
        Ok(opened)
    }
}

fn require_segments<'a>(segments: impl ExactSizeIterator<Item = &'a str>) -> Result<(), Error> {
    if !(1..=PIN_SEGMENT_LIMIT).contains(&segments.len()) {
        return Err(Error::Http {
            status: 400,
            text: format!("원본전송은 1~{PIN_SEGMENT_LIMIT}개 구간을 선택하세요."),
        });
    }
    let mut seen = HashSet::new();
    for name in segments {
        if !seen.insert(name) {
            return Err(Error::Http {
                status: 400,
                text: "원본전송에 중복된 구간이 있습니다.".into(),
            });
        }
    }
    Ok(())
}

pub(crate) fn summaries(root: &Path, segments: &[String]) -> Result<Manifest, Error> {
    require_segments(segments.iter().map(String::as_str))?;
    segments
        .iter()
        .map(|name| Ok((name.clone(), Opened::open(root, name)?.summary)))
        .collect()
}

pub(crate) fn prepare(root: &Path, selection: &Manifest) -> Result<Vec<Opened>, Error> {
    require_segments(selection.iter().map(|(name, _)| name.as_str()))?;
    selection
        .iter()
        .map(|(name, expected)| {
            let opened = Opened::open(root, name)?;
            if opened.summary != *expected {
                return Err(incomplete(name, "recording changed before upload"));
            }
            Ok(opened)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{prepare, summaries, Opened};
    use crate::{catalog, manager::Manager, Error};
    use std::{fs, io::Read, os::unix::fs::symlink, path::Path};

    fn add(root: &Path, name: &str) {
        let folder = root.join(name);
        fs::create_dir(&folder).unwrap();
        for file in [
            "fcamera.hevc",
            "qcamera.ts",
            "rlog.zst",
            "dcamera.hevc",
            "qlog",
        ] {
            fs::write(folder.join(file), file).unwrap();
        }
    }

    #[test]
    fn pin_selects_one_variant_per_kind_and_keeps_configured_scopes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        add(root, "a--0");
        let folder = root.join("a--0");
        for name in [
            "ecamera.hevc",
            "qcamera.mp4",
            "rlog.bz2",
            "rlog",
            "fcamera.ts",
        ] {
            fs::write(folder.join(name), b"data").unwrap();
        }
        let names = |files: Vec<catalog::SourceFile>| {
            files.into_iter().map(|file| file.name).collect::<Vec<_>>()
        };
        assert_eq!(
            names(Opened::open(root, "a--0").unwrap().summary),
            ["fcamera.hevc", "ecamera.hevc", "qcamera.ts", "rlog.zst"]
        );
        assert_eq!(
            names(catalog::file_summary(&folder).unwrap()),
            ["qcamera.ts", "rlog.zst"]
        );
        assert!(names(catalog::file_summary_scoped(&folder, true).unwrap())
            .contains(&"dcamera.hevc".to_owned()));
        for name in ["ecamera.hevc", "qcamera.ts", "rlog.zst"] {
            fs::write(folder.join(name), b"").unwrap();
        }
        assert_eq!(
            names(Opened::open(root, "a--0").unwrap().summary),
            ["fcamera.hevc", "qcamera.mp4", "rlog.bz2"]
        );
        fs::remove_file(folder.join("rlog.bz2")).unwrap();
        assert_eq!(
            names(Opened::open(root, "a--0").unwrap().summary),
            ["fcamera.hevc", "qcamera.mp4", "rlog"]
        );
    }

    #[test]
    fn pin_rejects_entire_incomplete_or_locked_selection_before_spawn() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        add(root, "a--0");
        add(root, "a--1");
        let segments = ["a--0".to_owned(), "a--1".to_owned()];
        let mut manager = Manager::new(root.join("no-worker"));
        assert!(summaries(root, &[]).is_err());
        assert!(matches!(
            summaries(root, &["a--0".into(), "a--0".into()]),
            Err(Error::Http { status: 400, .. })
        ));
        let too_many = (0..65).map(|i| format!("a--{i}")).collect::<Vec<_>>();
        assert!(matches!(
            summaries(root, &too_many),
            Err(Error::Http { status: 400, .. })
        ));
        for name in ["fcamera.hevc", "qcamera.ts", "rlog.zst", "other.lock"] {
            let path = root.join("a--1").join(name);
            fs::write(&path, b"").unwrap();
            assert!(summaries(root, &segments).is_err());
            assert!(matches!(
                manager.start_with_scope(root, &segments, None, catalog::Scope::Pin),
                Err(Error::Http { status: 409, .. })
            ));
            assert!(manager.jobs().unwrap().is_empty());
            fs::remove_file(&path).unwrap();
            if !name.ends_with(".lock") {
                assert!(summaries(root, &segments).is_err());
                fs::write(path, b"restored").unwrap();
            }
        }
    }

    #[test]
    fn default_and_original_upload_reject_cabin_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        add(root, "a--0");
        let folder = root.join("a--0");
        let cabin = folder.join("dcamera.hevc");
        for name in ["qcamera.ts", "rlog.zst"] {
            let path = folder.join(name);
            fs::remove_file(&path).unwrap();
            for hard in [false, true] {
                if hard {
                    fs::hard_link(&cabin, &path).unwrap();
                } else {
                    symlink(&cabin, &path).unwrap();
                }
                assert!(catalog::file_summary(&folder).is_err());
                assert!(Opened::open(root, "a--0").is_err());
                fs::remove_file(&path).unwrap();
            }
            fs::write(&path, b"restored").unwrap();
        }
    }

    #[test]
    fn pin_rejects_links_and_worker_never_switches_to_another_path() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        add(root, "a--0");
        let folder = root.join("a--0");
        let selection = summaries(root, &["a--0".into()]).unwrap();
        let mut opened = prepare(root, &selection).unwrap();
        let cabin = folder.join("dcamera.hevc");
        symlink(&folder, root.join("linked--0")).unwrap();
        assert!(Opened::open(root, "linked--0").is_err());
        for name in ["ecamera.hevc", "fcamera.hevc", "rlog.zst", "qcamera.ts"] {
            let path = folder.join(name);
            if path.exists() {
                fs::remove_file(&path).unwrap();
            }
            symlink(&cabin, &path).unwrap();
            assert!(prepare(root, &selection).is_err());
            fs::remove_file(&path).unwrap();
            if name != "ecamera.hevc" {
                fs::write(path, name).unwrap();
            }
        }
        fs::write(folder.join("ecamera.hevc"), b"added later").unwrap();
        assert!(prepare(root, &selection).is_err());
        fs::remove_file(folder.join("fcamera.hevc")).unwrap();
        symlink(&cabin, folder.join("fcamera.hevc")).unwrap();
        let mut content = String::new();
        opened[0].files[0].0.read_to_string(&mut content).unwrap();
        assert_eq!(content, "fcamera.hevc");
        fs::write(folder.join("rlog.lock"), b"").unwrap();
        assert!(opened[0].check_unlocked().is_err());
    }
}
