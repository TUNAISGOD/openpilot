//! 속도 이유. vturn, cam, eco, curve 처럼 설정속도와 다르게 달리는 까닭과 그 속도다.
//! 주행모드(연비·안전·일반·고속)와는 뜻이 달라 자리를 따로 둔다.

use core::fmt::Write;

use model::SpeedOverrideKind;
use scene::{Painter, Rgba};

use crate::layout::{Placed, Row, SpeedBlock, row};
use crate::{Look, Stay, Ui, round, tokens};

pub fn resolve(ui: &Ui<'_>) -> Option<(Row, Rgba)> {
    let t = tokens::speed_reason::get(ui.device);
    let navigation = &ui.now.navigation;
    let at = |label: &str, kph: f32| {
        let mut out = row([label]);
        let _ = write!(out, " {}", round(ui.speed(kph)));
        out
    };
    if let Some(reason) = &navigation.speed_override {
        let label = match (reason.label.trim(), reason.kind) {
            ("", SpeedOverrideKind::VehicleNavi) => "vNAVI",
            ("", SpeedOverrideKind::ExternalNavi) => "NAVI",
            ("", _) => "eco",
            (label, _) => label,
        };
        if ui.now.tuna.is_some() {
            return Some(tuna(ui, reason));
        }
        let text = reason.speed_kph.map_or_else(|| row([label]), |kph| at(label, kph));
        let slowing = reason.kind == SpeedOverrideKind::Slowdown;
        return Some((text, if slowing { t.caution } else { t.color }));
    }
    if ui.now.tuna.is_some() {
        return None;
    }
    let kind = if navigation.curve_is_ramp { "ramp" } else { "curve" };
    navigation.curve_speed_kph.map(|kph| (at(kind, kph), t.caution))
}

/// TUNA 의 이름과 색. 보라는 순정 내비, 주황은 외부 내비와 비전 감속, 초록은 에코다.
pub(crate) fn tuna(ui: &Ui<'_>, reason: &model::SpeedOverride) -> (Row, Rgba) {
    use crate::status::tuna_panel::{GREEN, ORANGE, PURPLE};
    use SpeedOverrideKind::*;
    let (fallback, color) = match reason.kind {
        VehicleNavi => ("vNAVI", PURPLE),
        ExternalNavi => ("NAVI", ORANGE),
        Slowdown => ("vTURN", ORANGE),
        Eco => ("ECO", GREEN),
        Normal => ("NAVI", tokens::speed_reason::get(ui.device).caution),
    };
    let mut label = row([reason.label.trim()]);
    label.make_ascii_uppercase();
    let name = label.trim_start_matches("HDA ").trim_start_matches("HDA_");
    let name = name.strip_prefix("N ").or_else(|| name.strip_prefix("T ")).unwrap_or(name);
    let name = name.split(':').next().unwrap_or_default();
    let mut text = row([match name {
        "" => fallback,
        "HDA" => "CAM",
        "VTURN" => "vTURN",
        "VNAVI" => "vNAVI",
        _ if reason.kind == Eco => "ECO",
        _ => name,
    }]);
    if let Some(kph) = reason.speed_kph {
        let _ = write!(text, " {}", round(ui.speed(kph)));
    }
    (text, color)
}

#[derive(Debug, Default)]
pub struct SpeedReason {
    shown: Stay<Placed>,
}

impl SpeedReason {
    pub fn draw(&mut self, ui: &Ui<'_>, block: &SpeedBlock, p: &mut Painter<'_>) {
        let Some((reason, shown)) = self.shown.follow(ui, block.reason) else { return };
        // C4 에서는 작은 카드가 이 자리를 쓰므로 사라지는 동안 겹치지 않게 바로 비운다.
        if block.is_reason_covered {
            return;
        }
        let look = Look::value(reason.size, reason.color).within(reason.w).faded(shown.presence());
        ui.text(p, &reason.text, reason.x, reason.y, look);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::testing::{fonts, ui};
    use model::{Device, SpeedOverride, UiSnapshot};

    fn text(change: impl FnOnce(&mut model::Navigation)) -> Option<Row> {
        let mut now = UiSnapshot::default();
        change(&mut now.navigation);
        resolve(&ui(&now, Device::C3, 0.0, &fonts())).map(|(text, _)| text)
    }

    #[test]
    fn an_active_override_wins_over_the_curve() {
        let reason = |label: &str, kind| SpeedOverride { label: label.into(), speed_kph: Some(52.4), kind };
        assert_eq!(text(|_| ()), None);
        assert_eq!(text(|n| n.curve_speed_kph = Some(40.0)).unwrap().as_str(), "curve 40");
        assert_eq!(
            text(|n| {
                n.curve_speed_kph = Some(40.0);
                n.speed_override = Some(reason(" vturn ", SpeedOverrideKind::Slowdown));
            })
            .unwrap()
            .as_str(),
            "vturn 52"
        );
        assert_eq!(
            text(|n| n.speed_override = Some(reason("", SpeedOverrideKind::ExternalNavi))).unwrap().as_str(),
            "NAVI 52"
        );
    }

    #[test]
    fn tuna_c4_labels_preserve_the_exact_vision_casing_without_vehicle_prefixes() {
        use crate::status::tuna_panel::{GREEN, ORANGE, PURPLE};
        use SpeedOverrideKind::*;
        let fonts = fonts();
        let now = UiSnapshot::default();
        let view = ui(&now, Device::C4, 0.0, &fonts);
        for label in ["CAM", "BUMP", "SECTION", "SCHOOL", "TURN", "RAMP", "CURVE", "ATC"] {
            for (prefix, kind, color) in [("HDA ", VehicleNavi, PURPLE), ("", ExternalNavi, ORANGE)] {
                let reason =
                    SpeedOverride { label: format!("{prefix}{label}"), speed_kph: Some(100.0), kind };
                let (text, actual) = tuna(&view, &reason);
                assert_eq!(text.as_str(), format!("{label} 100"));
                assert_eq!(actual, color);
            }
        }
        for (label, kind, expected, color) in [
            ("vturn", Slowdown, "vTURN 75", ORANGE),
            ("road", ExternalNavi, "ROAD 75", ORANGE),
            ("navi", ExternalNavi, "NAVI 75", ORANGE),
            ("eco", Eco, "ECO 75", GREEN),
        ] {
            let reason = SpeedOverride { label: label.into(), speed_kph: Some(75.0), kind };
            let (text, actual) = tuna(&view, &reason);
            assert_eq!((text.as_str(), actual), (expected, color));
        }
    }
}
