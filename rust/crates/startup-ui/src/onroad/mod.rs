//! The Modern onroad renderer (`openpilot/selfdrive/ui/onroad_native`): when it
//! may be used, how the display is lent to it and what happens when it fails.
//!
//! Ported from carrot-wip `selfdrive/ui/{renderer_select,native_host,
//! native_display,native_recorder}.py` (MIT). The library draws the road while
//! raylib waits; settings and dialogs take the display back.
//!
//! `CARROT_UI_RENDERER=legacy|native` wins over the `CarrotUiRenderer` setting.
//! The reason for a legacy screen is in the "onroad renderer" log lines.
mod display;
mod failures;
mod host;
#[expect(unsafe_code, reason = "C API of the onroad library and libdrm")]
mod library;
mod recorder;
pub use host::{Event, Host};
pub use recorder::{child as recorder_child, ARGUMENT as RECORDER_ARGUMENT};

use openpilot_logging::record::Level;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const PARAM: &str = "CarrotUiRenderer";
const ENV: &str = "CARROT_UI_RENDERER";
const WORKSPACE: &str = "openpilot/selfdrive/ui/onroad_native";
use library::LIBRARY;
const ABI: u32 = 3;

/// Why the Modern renderer is not used, or why it stopped.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Failure(pub String);
type Result<T> = std::result::Result<T, Failure>;
fn failure(text: impl Into<String>) -> Failure {
    Failure(text.into())
}
fn log(level: Level, text: impl std::fmt::Display) {
    crate::logging::emit(level, format!("onroad renderer: {text}"));
}

fn forced() -> Option<bool> {
    std::env::var(ENV).ok().map(|value| value == "native")
}

/// The map panel over the driving view exists only on the legacy screen.
fn wanted(params: &openpilot_params::Params) -> Option<&'static str> {
    if let Some(native) = forced() {
        return native.then_some("env");
    }
    let number = |key| {
        params
            .get(key)
            .ok()
            .flatten()
            .and_then(|value| String::from_utf8(value).ok())
            .and_then(|value| value.trim().parse::<i64>().ok())
    };
    (number(PARAM).unwrap_or(1) == 1 && number("ShowNavMap").unwrap_or(0) == 0).then_some("param")
}

/// Load the renderer before raylib opens its window. None keeps the legacy screen.
pub fn load(
    root: &Path,
    device: &str,
    language: &str,
    params: &openpilot_params::Params,
) -> Option<Host> {
    if device != "mici" {
        return None;
    }
    let source = wanted(params)?;
    let result = (|| {
        let mut failures = failures::Failures::new(params.directory(), forced().is_some());
        failures.begin()?;
        match find_library(root).and_then(|library| Host::new(root, &library, device, language)) {
            Ok(host) => Ok(host.with(failures)),
            Err(error) => {
                failures.finish();
                Err(error)
            }
        }
    })();
    match result {
        Ok(host) => {
            log(Level::Info, format!("native ({source})"));
            Some(host)
        }
        Err(error) => {
            log(
                Level::Warning,
                format!("legacy, {source} asked for native: {error}"),
            );
            None
        }
    }
}

/// The library shipped with this checkout, if it is whole.
fn find_library(root: &Path) -> Result<PathBuf> {
    let folder = root.join("rust/bin");
    let release: serde_json::Value = std::fs::read(root.join("rust/tuna-c4-manifest.json"))
        .map_err(|error| failure(format!("no manifest: {error}")))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes).map_err(|_| failure("unreadable manifest"))
        })?;
    let manifest = &release["ui"];
    if manifest["abi"].as_u64() != Some(u64::from(ABI)) {
        return Err(failure(format!("ABI {}, expected {ABI}", manifest["abi"])));
    }
    let assets = root.join(WORKSPACE).join("assets");
    for name in [
        "fonts/PretendardVariable.ttf",
        "images/carrot.png",
        "images/carrot-wheel.png",
        "images/carrot-wheel-cap.png",
        "images/carrot-wheel-lane.png",
        "images/experimental.png",
    ] {
        if !assets.join(name).is_file() {
            return Err(failure(format!("missing asset {name}")));
        }
    }
    let library = folder.join(LIBRARY);
    let bytes =
        std::fs::read(&library).map_err(|error| failure(format!("no {LIBRARY}: {error}")))?;
    if manifest["files"][LIBRARY]["sha256"].as_str()
        != Some(format!("{:x}", Sha256::digest(bytes)).as_str())
    {
        return Err(failure(format!("{LIBRARY} does not match its manifest")));
    }
    Ok(library)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_library_is_used_only_when_it_matches_its_manifest() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join(WORKSPACE);
        let folder = root.path().join("rust/bin");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(base.join("assets/fonts")).unwrap();
        std::fs::create_dir_all(base.join("assets/images")).unwrap();
        assert!(find_library(root.path()).is_err());
        std::fs::write(folder.join(LIBRARY), b"library").unwrap();
        for file in [
            "carrot.png",
            "carrot-wheel.png",
            "carrot-wheel-cap.png",
            "carrot-wheel-lane.png",
            "experimental.png",
        ] {
            std::fs::write(base.join("assets/images").join(file), b"image").unwrap();
        }
        std::fs::write(base.join("assets/fonts/PretendardVariable.ttf"), b"font").unwrap();
        let write = |abi: u32, digest: String| {
            let manifest =
                serde_json::json!({"ui": {"abi": abi, "files": {LIBRARY: {"sha256": digest}}}});
            std::fs::write(
                root.path().join("rust/tuna-c4-manifest.json"),
                manifest.to_string(),
            )
            .unwrap();
        };
        let digest = format!("{:x}", Sha256::digest(b"library"));
        write(ABI, digest.clone());
        assert_eq!(find_library(root.path()).unwrap(), folder.join(LIBRARY));
        write(ABI + 1, digest.clone());
        assert!(find_library(root.path()).is_err());
        write(ABI, "0".repeat(64));
        assert!(find_library(root.path()).is_err());
        write(ABI, digest);
        std::fs::remove_file(base.join("assets/fonts/PretendardVariable.ttf")).unwrap();
        assert!(find_library(root.path()).is_err());
    }
    #[test]
    fn the_map_panel_keeps_the_legacy_screen() {
        let root = tempfile::tempdir().unwrap();
        let params = openpilot_params::Params::open(root.path(), "d").unwrap();
        assert_eq!(wanted(&params), Some("param"));
        params.put("ShowNavMap", b"1").unwrap();
        assert_eq!(wanted(&params), None);
        params.put("ShowNavMap", b"0").unwrap();
        params.put(PARAM, b"0").unwrap();
        assert_eq!(wanted(&params), None);
    }
}
