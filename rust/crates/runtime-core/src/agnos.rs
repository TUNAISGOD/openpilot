//! The target comes from the board, never the OS currently running during an upgrade.
use std::{fs, io, path::Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub version: &'static str,
    pub manifest: &'static str,
}

const C3: Target = Target {
    version: "19.8-carrot-bt1",
    manifest: "agnos-tici.json",
};
// C3X still builds locally with the compiler and LLVM supplied by 19.8.
const C3X: Target = Target {
    version: "19.8-carrot-bt1",
    manifest: "agnos-tizi.json",
};
const C4: Target = Target {
    version: "20.8-carrot-bt1",
    manifest: "agnos.json",
};

fn select(model: &str) -> io::Result<Target> {
    let model = model
        .trim_end_matches(['\0', '\r', '\n'])
        .to_ascii_lowercase();
    match model.strip_prefix("comma ").unwrap_or(&model) {
        "c3" | "tici" => Ok(C3),
        "c3x" | "tizi" => Ok(C3X),
        "c4" | "mici" => Ok(C4),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown AGNOS device model",
        )),
    }
}

pub fn target(system: &Path) -> io::Result<Target> {
    select(&fs::read_to_string(
        system.join("sys/firmware/devicetree/base/model"),
    )?)
}

pub fn supported(version: &str) -> bool {
    version == C3.version || version == C4.version
}

pub fn package_matches(system: &Path, version: &str) -> bool {
    match system.join("AGNOS").try_exists() {
        Ok(true) => target(system).is_ok_and(|board| board.version == version),
        Ok(false) => supported(version), // PC packaging and offline validation
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boards_select_one_image_and_reject_stale_packages() {
        let root = tempfile::tempdir().unwrap();
        let system = root.path();
        let model = system.join("sys/firmware/devicetree/base/model");
        fs::create_dir_all(model.parent().unwrap()).unwrap();
        assert!(package_matches(system, C4.version));
        assert!(package_matches(system, C3.version));
        assert!(!package_matches(system, "20.8"));
        fs::write(system.join("AGNOS"), "").unwrap();
        assert!(!package_matches(system, C4.version));
        for (name, expected, wrong) in [
            ("comma tici", C3, C4),
            ("C3", C3, C4),
            ("comma tizi", C3X, C4),
            ("C3X", C3X, C4),
            ("comma mici", C4, C3),
            ("C4", C4, C3),
        ] {
            fs::write(&model, format!("{name}\0\n")).unwrap();
            fs::write(system.join("VERSION"), wrong.version).unwrap();
            assert_eq!(target(system).unwrap(), expected);
            assert!(package_matches(system, expected.version));
            assert!(!package_matches(system, wrong.version));
        }
        for name in ["", "other", "comma c4x", "mi\0ci"] {
            fs::write(&model, name).unwrap();
            assert!(target(system).is_err());
            assert!(!package_matches(system, C3.version));
            assert!(!package_matches(system, C4.version));
        }
    }
}
