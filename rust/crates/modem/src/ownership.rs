use std::path::Path;

/// AGNOS 20.8 owns PPP, even
/// while modem.service is restarting. Never infer ownership from a PID.
pub fn app_owns_modem(root: &Path) -> bool {
    if root.join("usr/lib/systemd/system/modem.service").is_file() {
        return false;
    }
    let Ok(model) = std::fs::read_to_string(root.join("sys/firmware/devicetree/base/model")) else {
        return false;
    };
    let model = model.trim_end_matches(['\0', '\r', '\n']).to_ascii_lowercase();
    matches!(
        model.strip_prefix("comma ").unwrap_or(&model),
        "mici" | "c4" | "tizi" | "c3x" | "tici" | "c3"
    )
}
