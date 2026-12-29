use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    Default,
    Eco,
    Apply,
    Vehicle,
    External,
}
impl ColorMode {
    pub const fn code(self) -> u8 {
        match self {
            Self::Default => 0,
            Self::Eco => 1,
            Self::Apply => 2,
            Self::Vehicle => 3,
            Self::External => 4,
        }
    }
}
fn strip(value: &str) -> &str {
    value.trim_matches(|ch: char| ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch))
}
fn label(source: &str) -> String {
    match source {
        "atc" | "atc2" => "turn".into(),
        "hda" => "cam".into(),
        "hda_section" => "section".into(),
        "hda_bump" => "bump".into(),
        "hda_curve" => "curve".into(),
        "hda_ramp" => "ramp".into(),
        "hda_atc" => "atc".into(),
        "cam" | "section" | "bump" | "police" | "waze" | "road" | "route" | "school" | "gas"
        | "vturn" | "model" | "turn" => source.into(),
        _ => source.chars().take(8).collect(),
    }
}
/// `deceleration_source_presentation`; `vehicle_navi_active` is the stock
/// navigation being the active guide (available and no external navigation).
pub fn reason(source: &str, provider: &str, vehicle_navi_active: bool) -> (String, ColorMode) {
    let source = strip(source).to_lowercase();
    let (mut text, mode) = if source.is_empty() {
        ("apply".into(), ColorMode::Apply)
    } else if source == "gas" && vehicle_navi_active {
        ("gas".into(), ColorMode::Vehicle)
    } else if matches!(
        source.as_str(),
        "hda"
            | "hda_section"
            | "hda_bump"
            | "hda_curve"
            | "hda_ramp"
            | "hda_atc"
            | "school"
            | "cam:v"
            | "bump:v"
            | "curve:v"
            | "ramp:v"
            | "school:v"
    ) {
        (label(&source), ColorMode::Vehicle)
    } else if matches!(
        source.as_str(),
        "cam" | "section" | "bump" | "police" | "waze" | "road" | "atc" | "atc2" | "route"
    ) || source.ends_with(":n")
    {
        (
            label(source.strip_suffix(":n").unwrap_or(&source)),
            ColorMode::External,
        )
    } else if let Some(base) = source.strip_suffix(":v") {
        (
            label(base),
            if matches!(
                base,
                "cam" | "section" | "bump" | "curve" | "ramp" | "school"
            ) {
                ColorMode::Vehicle
            } else {
                ColorMode::Apply
            },
        )
    } else if let Some(base) = source.strip_suffix(":c") {
        (label(base), ColorMode::Apply)
    } else {
        (label(&source), ColorMode::Apply)
    };
    let prefix = match provider {
        "hda" => Some("HDA"),
        "naver_v1" => Some("N"),
        "tmap_legacy" => Some("T"),
        _ => None,
    };
    if let Some(prefix) = prefix {
        text = format!("{prefix} {text}");
    }
    (text, mode)
}
/// Full label for the remote HUD.
#[must_use]
pub fn vehicle_navi_junction(kind: u64, side: u64, distance_m: f64) -> String {
    junction_label(kind, side, distance_m, false)
}

/// MICI shares this row with the driving mode, leaving as little as 105 px.
#[must_use]
pub fn compact_vehicle_navi_junction(kind: u64, side: u64, distance_m: f64) -> String {
    junction_label(kind, side, distance_m, true)
}

fn junction_label(kind: u64, side: u64, distance_m: f64, compact: bool) -> String {
    if !distance_m.is_finite() || side > 2 || (kind == 1 && side == 0 && distance_m == 500.) {
        return String::new();
    }
    let name = match kind {
        1 => "분기",
        2 => "합류",
        _ => return String::new(),
    };
    let rounded = distance_m.round_ties_even();
    let distance = if rounded <= 0. {
        "진입".to_owned()
    } else {
        format!("{rounded:.0}m")
    };
    let prefix = match (side, compact) {
        (1, false) => "← 좌측 ",
        (2, false) => "우측 ",
        (1, true) => "← ",
        _ => "",
    };
    let suffix = if side == 2 { " →" } else { "" };
    format!("{prefix}{name} {distance}{suffix}")
}

pub struct Navigation<'a> {
    pub vehicle_available: bool,
    pub external_active: bool,
    pub owner: &'a str,
    pub lifecycle: &'a str,
}
impl Navigation<'_> {
    pub fn status(&self) -> Option<(&'static str, ColorMode)> {
        if !self.lifecycle.is_empty() {
            if self.lifecycle == "guiding" && !self.owner.is_empty() {
                return Some((
                    match self.owner {
                        "naver_v1" => "NAVER",
                        "tmap_legacy" => "TMAP",
                        _ => "NAVI",
                    },
                    ColorMode::External,
                ));
            }
            return self
                .vehicle_available
                .then_some(("vNAVI", ColorMode::Vehicle));
        }
        if self.external_active {
            Some(("NAVI", ColorMode::External))
        } else {
            self.vehicle_available
                .then_some(("vNAVI", ColorMode::Vehicle))
        }
    }
}
pub fn external_connected(remote: &str, connected: bool) -> bool {
    !strip(remote).is_empty() || connected
}
#[derive(Serialize)]
pub struct Override {
    pub active: bool,
    pub speed_kph: f64,
    pub label: String,
    pub speed_color_mode: u8,
    pub force_persist: bool,
}
pub struct SetSpeed<'a> {
    pub cruise_target: Option<f64>,
    pub desired_speed: Option<f64>,
    pub source: &'a str,
    pub provider: &'a str,
    pub set_speed_kph: f64,
    pub max_label: &'a str,
    pub vehicle_navi_active: bool,
}
impl SetSpeed<'_> {
    pub fn compute(&self) -> Override {
        if let Some(target) = self
            .cruise_target
            .filter(|target| *target > self.set_speed_kph + 0.5)
        {
            return Override {
                active: true,
                speed_kph: target,
                label: "eco".into(),
                speed_color_mode: ColorMode::Eco.code(),
                force_persist: true,
            };
        }
        if let Some(speed) = self
            .desired_speed
            .filter(|speed| *speed > 0.0 && *speed < 200.0 && *speed < self.set_speed_kph)
        {
            let (label, mode) = reason(self.source, self.provider, self.vehicle_navi_active);
            return Override {
                active: true,
                speed_kph: speed,
                label,
                speed_color_mode: mode.code(),
                force_persist: true,
            };
        }
        Override {
            active: false,
            speed_kph: self.set_speed_kph,
            label: self.max_label.into(),
            speed_color_mode: ColorMode::Default.code(),
            force_persist: false,
        }
    }
}

#[cfg(test)]
mod junction_tests {
    use super::*;

    #[test]
    fn arrow_follows_the_maneuver_in_both_widths() {
        for (kind, side, full, short, entering) in [
            (1, 1, "← 좌측 분기 250m", "← 분기 250m", "← 좌측 분기 진입"),
            (1, 2, "우측 분기 250m →", "분기 250m →", "우측 분기 진입 →"),
            (2, 1, "← 좌측 합류 250m", "← 합류 250m", "← 좌측 합류 진입"),
            (2, 2, "우측 합류 250m →", "합류 250m →", "우측 합류 진입 →"),
            (2, 0, "합류 250m", "합류 250m", "합류 진입"),
        ] {
            assert_eq!(vehicle_navi_junction(kind, side, 250.), full);
            assert_eq!(compact_vehicle_navi_junction(kind, side, 250.), short);
            assert_eq!(vehicle_navi_junction(kind, side, 0.), entering);
        }
        assert!(vehicle_navi_junction(1, 0, 500.).is_empty());
        assert!(compact_vehicle_navi_junction(1, 0, 500.).is_empty());
        assert!(vehicle_navi_junction(1, 1, f64::NAN).is_empty());
    }
}
