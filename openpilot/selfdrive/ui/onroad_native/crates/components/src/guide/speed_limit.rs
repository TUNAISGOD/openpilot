//! 제한속도. 표지판은 늘 같은 모양이고, 넘으면 위에 넘은 만큼을 적는다. 깜박이지 않는다.
//! 카메라 앞에서는 `CAM`이 늘 같은 자리에 있고, 넘은 만큼은 그 위에 빨간 판으로 쌓는다.

use core::fmt::Write;

use arrayvec::ArrayString;
use scene::{InkBounds, Painter, Point, Rect};

use crate::layout::Layout;
use crate::state::SpeedLimit as Limit;
use crate::tokens::{color, speed_limit};
use crate::{FittedNumber, Hold, Look, Stay, Ui, round};

/// 이보다 오래 표지판이 없었으면 넘은 기억을 잊는다(초).
const MEMORY: f64 = 0.5;

/// 제한속도 근처에서 색이 오락가락하지 않게 넘은 상태를 붙잡는다.
#[derive(Clone, Copy, Debug, Default)]
struct Over {
    last: Option<(i32, f64)>,
    on: bool,
}

impl Over {
    /// `margin`보다 넘으면 켜고, 제한속도 아래로 내려와야 끈다. 제한속도가 바뀌면 새로 정한다.
    fn follow(&mut self, limit: i32, speed: f32, margin: f32, time: f64) -> bool {
        let same = self.last.is_some_and(|(seen, at)| seen == limit && (time - at).abs() < MEMORY);
        let bound = limit as f32;
        self.on = speed > bound + margin || (same && self.on && speed >= bound);
        self.last = Some((limit, time));
        self.on
    }
}

/// 보여줄 제한속도와 표지판 가운데.
fn resolve(ui: &Ui<'_>, layout: &Layout) -> Option<(Limit, Point)> {
    match &layout.guide {
        Some(block) => block.limit.map(|limit| (limit, block.sign)),
        None => {
            let at = Point::new(ui.width() - speed_limit::c4::INSET_X, speed_limit::c4::Y);
            Limit::of(&ui.now.navigation.speed_limits).map(|limit| (limit, at))
        }
    }
}

/// 제한속도를 넘은 만큼.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Extra {
    by: i32,
    camera: bool,
}

impl Extra {
    fn text(self) -> ArrayString<16> {
        let mut out = ArrayString::new();
        // 열여섯 칸이면 어떤 수도 들어간다.
        let _ = write!(out, "+{}", self.by);
        out
    }
}

#[derive(Debug, Default)]
pub struct SpeedLimit {
    over: Over,
    extra: Hold,
    label: Stay<Extra>,
    /// 마지막으로 적은 숫자와 그 칠해지는 범위
    ink: Option<(i32, InkBounds)>,
}

impl SpeedLimit {
    pub fn draw(&mut self, ui: &Ui<'_>, layout: &Layout, p: &mut Painter<'_>) {
        let Some((limit, center)) = resolve(ui, layout) else { return };
        let t = speed_limit::get(ui.device);
        Self::draw_plate(ui, p, center);
        let Some(kph) = limit.kph else {
            // 숫자가 사라진 프레임부터 과속 상태와 사라지는 중인 배지도 지운다.
            *self = Self::default();
            // C4에서는 8×4 픽셀 막대 세 개를 3픽셀씩 띄워 가운데에 맞춘다.
            let half = (t.radius * 0.07).round();
            let step = (t.radius * 0.38).round();
            for x in [center.x - step, center.x, center.x + step] {
                p.fill_rect(Rect::new(x - 2.0 * half, center.y - half, 4.0 * half, 2.0 * half), t.ink);
            }
            return;
        };
        let shown = round(ui.speed(kph as f32));
        let over = self.over.follow(shown, ui.speed(ui.now.car.speed_kph), t.over, ui.time);
        self.draw_number(ui, p, shown, center);
        if ui.is_c3() {
            let at = Point::new(center.x, center.y - t.radius * t.label_lift);
            self.draw_label(ui, p, shown, over, limit.camera, at);
        }
    }

    /// 표지판 위 글자. 옆으로 늘이지 않고 쌓아서 오른쪽 여백과 회전 안내를 지킨다.
    fn draw_label(
        &mut self,
        ui: &Ui<'_>,
        p: &mut Painter<'_>,
        limit: i32,
        over: bool,
        camera: bool,
        at: Point,
    ) {
        let t = speed_limit::get(ui.device);
        let look = |color| Look::value(speed_limit::c3::LABEL_SIZE, color).centered();
        let by = (round(ui.speed(ui.now.car.speed_kph)) - limit) as f32;
        let by = round(self.extra.follow(ui, by, t.over_interval, t.over_jump));
        let extra = (over && by > 0).then_some(Extra { by, camera });
        let label = self.label.follow(ui, extra).filter(|(_, shown)| shown.presence() > 0.01);
        let on_sign = label.is_some_and(|(extra, _)| !extra.camera);
        if let Some((extra, shown)) = label {
            let look = look(t.label_over).faded(shown.presence());
            if extra.camera {
                ui.badge(p, &extra.text(), at.x, at.y - speed_limit::c3::OVER_RISE, look);
            } else {
                ui.text(p, &extra.text(), at.x, at.y, look);
            }
        }
        if camera && !on_sign {
            ui.text(p, "CAM", at.x, at.y, look(t.label));
        }
    }

    fn draw_plate(ui: &Ui<'_>, p: &mut Painter<'_>, center: Point) {
        let t = speed_limit::get(ui.device);
        let (r, face) = (t.radius, ui.ink(t.face));
        let plate = Rect::new(center.x - r, center.y - r, r * 2.0, r * 2.0);
        p.soft_shadow(plate, r, r * 0.03, r * 0.16, color::SCRIM.alpha(t.shadow_alpha));
        p.fill_circle(center, r, face);
        p.fill_circle(center, r * t.ring_outer, t.ring);
        p.fill_circle(center, r * t.ring_inner, face);
    }

    fn draw_number(&mut self, ui: &Ui<'_>, p: &mut Painter<'_>, limit: i32, center: Point) {
        let t = speed_limit::get(ui.device);
        let r = t.radius;
        let mut digits = ArrayString::<12>::new();
        if write!(digits, "{limit}").is_err() {
            return;
        }
        let ink = match self.ink {
            Some((of, ink)) if of == limit => ink,
            _ => ui.number_ink(&digits),
        };
        self.ink = Some((limit, ink));
        let wide = if digits.len() > 2 { t.digit_width3 } else { t.digit_width };
        let fit = FittedNumber { max_width: r * wide, max_size: r * t.digit_width, color: t.ink, ink };
        ui.fitted_number(p, &digits, center, fit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Memory;
    use crate::ui::testing::{fonts, ui};
    use model::{Device, SpeedLimits, UiSnapshot};
    use scene::{Item, Scene};

    const MARGIN: f32 = speed_limit::C3.over;

    #[test]
    fn the_warning_turns_off_only_below_the_limit() {
        let mut over = Over::default();
        let mut at = |kph, time| over.follow(60, kph, MARGIN, time);
        assert!(!at(62.0, 0.0));
        assert!(at(62.1, 0.05));
        assert!(at(60.0, 0.1));
        assert!(!at(59.9, 0.15));
        assert!(!at(61.0, 0.2));
    }

    #[test]
    fn a_new_limit_or_a_long_gap_starts_over() {
        let mut over = Over::default();
        assert!(over.follow(60, 71.0, MARGIN, 0.0));
        assert!(!over.follow(70, 71.0, MARGIN, 0.05));
        assert!(over.follow(70, 73.0, MARGIN, 0.1));
        assert!(!over.follow(70, 71.0, MARGIN, 0.7));
    }

    #[test]
    fn the_label_tells_how_much_over() {
        assert_eq!(Extra { by: 11, camera: false }.text().as_str(), "+11");
        assert_eq!(Extra { by: 7, camera: true }.text().as_str(), "+7");
    }

    #[test]
    fn dashes_clear_camera_and_overspeed_before_the_same_limit_returns() {
        let fonts = fonts();
        for device in [Device::C3, Device::C4] {
            let mut sign = SpeedLimit::default();
            let mut draw = |time, speed, camera, road| {
                let mut now = UiSnapshot::default();
                now.car.speed_kph = speed;
                now.navigation.speed_limits =
                    SpeedLimits { camera_kph: camera, camera_kind: 1, road_kph: road };
                let ui = ui(&now, device, time, &fonts);
                let layout = Layout::new(&ui, &mut Memory::default());
                let mut scene = Scene::default();
                sign.draw(&ui, &layout, &mut Painter::new(&mut scene));
                (sign.over.on, scene.items)
            };
            assert!(draw(0.0, 55.0, 50.0, -1.0).0);
            let (over, items) = draw(0.05, 55.0, 0.0, -1.0);
            assert!(!over);
            assert!(!items.iter().any(|item| matches!(item, Item::Text(_))));
            let ink = speed_limit::get(device).ink;
            let bars = items.iter().filter(|item| matches!(item, Item::Shape(s) if s.color == ink));
            assert_eq!(bars.count(), 3);
            let (over, items) = draw(0.1, 51.0, 0.0, 50.0);
            assert!(!over);
            assert_eq!(items.iter().filter(|item| matches!(item, Item::Text(_))).count(), 1);
        }
    }

    #[test]
    fn both_devices_show_the_same_limit() {
        let fonts = fonts();
        let limit = |limits: SpeedLimits, device| {
            let mut now = UiSnapshot::default();
            now.navigation.speed_limits = limits;
            let ui = ui(&now, device, 0.0, &fonts);
            let layout = Layout::new(&ui, &mut Memory::default());
            resolve(&ui, &layout).map(|(limit, _)| (limit.kph, limit.camera))
        };
        for device in [Device::C3, Device::C4] {
            let camera = SpeedLimits { camera_kph: 60.0, camera_kind: 1, road_kph: 80.0 };
            assert_eq!(limit(camera, device), Some((Some(60), true)));
            let road = SpeedLimits { camera_kph: 0.0, ..camera };
            assert_eq!(limit(road, device), Some((Some(80), false)));
            assert_eq!(limit(SpeedLimits { road_kph: -1.0, ..road }, device), Some((None, false)));
            assert_eq!(limit(SpeedLimits::default(), device), None);
        }
    }
}
