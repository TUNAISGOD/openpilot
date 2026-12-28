use super::*;
use crate::onroad::model_renderer::math;
use crate::{
    onroad::hud::{
        common::{GREEN, WHITE},
        compact,
        presentation::{ColorMode, Navigation},
        slots::{fit, Slot, Slots, LAVENDER},
        style::{self, Anchor, Text},
    },
    paint::color,
    params::Read,
};
use openpilot_ui_framework::{
    draw::{ImageDraw, RoundedOutline},
    geometry::{Point, Rect},
    text::Font,
    text_layout,
};

const SPEED_FONT: f64 = 40.;
const SPEED_HEIGHT: f64 = 40.;
const LABEL_FONT: f64 = 22.;
const LABEL_HEIGHT: f64 = 21.;
const LEFT_WIDTH: f64 = 58.;
const RIGHT_WIDTH: f64 = 68.;
// speed_bg.png (307x115) bakes the green cruise arc at x=198..268 (center 233), y=0..16;
// the bottom swirl starts at y=70. Draw two source crops without touching the scissor state
// so the parent content clip stays intact and the arc stays centered above cruise_x.
const SWIRL_SRC_TOP: f64 = 40.;
const ARC_SRC_X: f64 = 198.;
const ARC_SRC_WIDTH: f64 = 71.;
const ARC_SRC_HEIGHT: f64 = 24.;
const ARC_Y_OFFSET: f64 = 1.;
const CRUISE_CENTER_Y_OFFSET: f64 = 37.; // y(115) + 37 = 152 -> clears arc (116..132) and swirl (185)
const ORANGE: u32 = color(255, 145, 0, 245);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DriveMode {
    label: &'static str,
    tint: u32,
}

impl DriveMode {
    pub(super) fn read(
        sm: &openpilot_messaging::state::State,
        now: f64,
        language: &str,
    ) -> Option<Self> {
        if !sm.topic("longitudinalPlan").ok()?.fresh(now, 0.5) {
            return None;
        }
        let (ko, en, zh, tint) = match messages::longitudinal_plan(sm).ok()?.get_my_driving_mode() {
            1 => ("연비", "Eco", "经济", color(0, 255, 0, 255)),
            2 => ("안전", "Safe", "安全", color(255, 165, 0, 255)),
            3 => ("일반", "Normal", "普通", WHITE),
            4 => ("고속", "Sport", "运动", color(255, 0, 0, 255)),
            _ => return None,
        };
        let label = match language.split(['-', '_']).next() {
            Some("ko") => ko,
            Some("zh") => zh,
            _ => en,
        };
        Some(Self { label, tint })
    }

    fn draw(self, draw: &mut dyn Draw, x: f64, y: f64) -> Result<(), Error> {
        // Under the current speed, below even the 200 px blind-spot overlay.
        let rect = Rect {
            x: math::float(x + 38.),
            y: math::float(y + 97.),
            width: 84.,
            height: 26.,
        };
        draw.rounded(rect, 0.65, self.tint)?;
        let size = fit(draw, self.label, 21., 74., 22.);
        style::text(
            draw,
            Text {
                value: self.label,
                position: [x + 80., y + 110.],
                size,
                font: Font::Display,
                color: color(0, 0, 0, 255),
                anchor: Anchor::Center,
                border: 0.,
                shadow: 0.,
                y_offset: 0.,
            },
        )
    }
}

pub(super) struct SpeedRow {
    cruise_x: f64,
    centers: [Option<(f64, f64)>; 2],
    gear_y: f64,
}

impl SpeedRow {
    pub(super) fn new(rect: Rect, width: f64, height: f64) -> Self {
        let original = (f64::from(rect.x) + 10.).trunc() + width * 0.76;
        let gear_y = (f64::from(rect.y) + f64::from(rect.height) - height * 0.5 - 5.).trunc();
        // Expand both cells to the left, retaining the compact HUD's narrow-screen
        // guards, 6 px between cells and 7 px to the driver inset.
        let [left, right] = compact::speed_cells(rect, original, gear_y);
        let left_extra = LEFT_WIDTH - compact::SLOT_WIDTH;
        let right_extra = RIGHT_WIDTH - compact::SLOT_WIDTH;
        Self {
            cruise_x: original - left_extra - right_extra,
            centers: [
                left.map(|[x, _]| (x - right_extra - left_extra / 2., LEFT_WIDTH)),
                right.map(|[x, _]| (x - right_extra / 2., RIGHT_WIDTH)),
            ],
            gear_y,
        }
    }

    fn gear_rect(&self, x: f64, width: f64) -> Rect {
        Rect {
            x: math::float((x + width - 44.0 - 14.0 + 70.0).trunc()),
            y: math::float(self.gear_y),
            width: 44.0,
            height: 54.0,
        }
    }

    fn center_y(&self) -> f64 {
        // Keep the value clear of the gear outline (3) and text shadow (3).
        self.gear_y - 8. - SPEED_HEIGHT / 2.
    }

    fn cruise_center_y(&self) -> f64 {
        // Sit below the relocated green arc (y+1..y+17) and well above the bottom swirl (y+70).
        self.gear_y - 57. + CRUISE_CENTER_Y_OFFSET
    }

    pub(super) fn label_top(&self) -> f64 {
        // Keep >= 6 px between label and value to clear the 3 px shadow + 1 px outline.
        self.center_y() - SPEED_HEIGHT / 2. - 6. - LABEL_HEIGHT
    }

    fn current_width(&self, left: f64) -> f64 {
        self.cruise_x - compact::CRUISE_WIDTH / 2. - 8. - left
    }

    fn draw_current(&self, draw: &mut dyn Draw, speed: &str, x: f64, y: f64) -> Result<f64, Error> {
        let speed_x = x + 18.;
        let speed_size = fit(draw, speed, 80., self.current_width(speed_x), 82.);
        let measured = text_layout::measure(draw, Font::Display, speed, speed_size, 0.0);
        style::text(
            draw,
            Text {
                value: speed,
                position: [speed_x, (y + 51. - f64::from(measured.y) * 0.5).trunc()],
                size: speed_size,
                font: Font::Display,
                color: WHITE,
                anchor: Anchor::LeftTop,
                border: 2.0,
                shadow: 3.0,
                y_offset: 0.0,
            },
        )?;
        Ok(f64::from(measured.x))
    }

    fn draw_speed_bg(
        &self,
        draw: &mut dyn Draw,
        texture: Texture,
        x: f64,
        y: f64,
    ) -> Result<(), Error> {
        let width = f64::from(texture.width);
        let height = f64::from(texture.height);
        draw.image(ImageDraw {
            id: texture.id,
            source: Rect {
                x: 0.0,
                y: math::float(SWIRL_SRC_TOP),
                width: math::float(width),
                height: math::float((height - SWIRL_SRC_TOP).max(0.)),
            },
            destination: Rect {
                x: math::float(x),
                y: math::float(y + SWIRL_SRC_TOP),
                width: math::float(width),
                height: math::float((height - SWIRL_SRC_TOP).max(0.)),
            },
            origin: Point::default(),
            rotation: 0.0,
            tint: WHITE,
        })?;
        draw.image(ImageDraw {
            id: texture.id,
            source: Rect {
                x: math::float(ARC_SRC_X),
                y: 0.0,
                width: math::float(ARC_SRC_WIDTH),
                height: math::float(ARC_SRC_HEIGHT),
            },
            destination: Rect {
                x: math::float(self.cruise_x - ARC_SRC_WIDTH / 2.),
                y: math::float(y + ARC_Y_OFFSET),
                width: math::float(ARC_SRC_WIDTH),
                height: math::float(ARC_SRC_HEIGHT),
            },
            origin: Point::default(),
            rotation: 0.0,
            tint: WHITE,
        })
    }

    fn draw_hint(
        &self,
        draw: &mut dyn Draw,
        center: f64,
        cell_width: f64,
        slot: &Slot,
    ) -> Result<(), Error> {
        let tint = match slot.color_mode {
            2 | 4 => ORANGE,
            3 => LAVENDER,
            _ => GREEN,
        };
        for (text, size, center_y, max_height) in [
            (
                &slot.label,
                LABEL_FONT,
                self.label_top() + LABEL_HEIGHT / 2.,
                LABEL_HEIGHT,
            ),
            (&slot.value, SPEED_FONT, self.center_y(), SPEED_HEIGHT),
        ] {
            let size = fit(draw, text, size, cell_width, max_height);
            common::styled(draw, text, [center, center_y], size, tint, Anchor::Center)?;
        }
        Ok(())
    }

    fn draw_set(&self, draw: &mut dyn Draw, set: &str, pulse: f64) -> Result<(), Error> {
        let size = fit(
            draw,
            set,
            SPEED_FONT + 8. * pulse,
            compact::CRUISE_WIDTH,
            SPEED_HEIGHT + 8. * pulse,
        );
        style::text(
            draw,
            Text {
                value: set,
                position: [self.cruise_x, self.cruise_center_y() + 3. * pulse],
                size,
                font: Font::Display,
                color: GREEN,
                anchor: Anchor::Center,
                border: 1. + 2. * pulse,
                shadow: 3.,
                y_offset: 0.,
            },
        )
    }
}

// vNAVI and NAVI share one place and size. Only the color tells them apart.
fn draw_navigation(
    draw: &mut dyn Draw,
    (label, mode): (&str, ColorMode),
    position: [f64; 2],
    width: f64,
) -> Result<(), Error> {
    let size = fit(draw, label, 26., width, 28.);
    style::text(
        draw,
        Text {
            value: label,
            position,
            size,
            font: Font::Display,
            color: if mode == ColorMode::Vehicle {
                LAVENDER
            } else {
                ORANGE
            },
            anchor: Anchor::LeftTop,
            border: 1.0,
            shadow: 3.0,
            y_offset: 0.0,
        },
    )
}

impl Hud {
    // Draw the changing set speed once, outside the cached layer. The pulse stays
    // in its column even at its largest, clear of the junction and both hints.
    pub(super) fn draw_cruise(&mut self, draw: &mut dyn Draw, row: &SpeedRow) -> Result<(), Error> {
        if self.animation_time > 0. {
            let elapsed = (self.context.now_monotonic)() - self.animation_started;
            self.animation_time = (120. - 12. * (1. + elapsed * 20.)).max(0.);
        }
        let set = if self.debug_speed {
            "123"
        } else if self.engaged && self.cruise_set {
            self.cruise_text_last.as_str()
        } else {
            "--"
        };
        let pulse = if set == self.animation_text.as_str() {
            (self.animation_time / 100.).clamp(0., 1.)
        } else {
            0.
        };
        row.draw_set(draw, set, pulse)
    }

    pub(super) fn panel(
        &self,
        draw: &mut dyn Draw,
        row: &SpeedRow,
        decel: Option<decel::Hint>,
        drive_mode: Option<DriveMode>,
    ) -> Result<(), Error> {
        let rect = self.state.rect;
        let width = f64::from(self.speed_bg.width);
        let height = f64::from(self.speed_bg.height);
        let x = (f64::from(rect.x) + 10.0).trunc();
        let y = (f64::from(rect.y) + f64::from(rect.height) - height - 10.0).trunc();
        row.draw_speed_bg(draw, self.speed_bg, x, y)?;
        let speed = if self.debug_speed {
            "123".into()
        } else {
            format!("{:.0}", self.speed)
        };
        let speed_x = x + 18.;
        let speed_width = row.draw_current(draw, &speed, x, y)?;
        if let Some(mode) = drive_mode {
            mode.draw(draw, x, y)?;
        }
        let (mode, tint) = if self.debug_speed {
            ("safe".into(), GREEN)
        } else {
            common::driving_status(&self.context)?
        };
        let mut mode_width = 0.;
        if !mode.is_empty() {
            let mode_size = fit(draw, &mode, 25., compact::MODE_WIDTH, 25.);
            let measured = text_layout::measure(draw, Font::Display, &mode, mode_size, 0.0);
            mode_width = f64::from(measured.x);
            common::styled(
                draw,
                &mode,
                [
                    x + 5.0,
                    (y + height * 0.05 - f64::from(measured.y) * 0.5 - 15.0).trunc(),
                ],
                mode_size,
                tint,
                Anchor::LeftTop,
            )?;
        }
        let metric = self.context.ui.borrow().realtime.value.is_metric;
        let speed_scale = if metric { 1.0 } else { 0.621371 };
        let messages = self.context.messages.borrow();
        let man = messages::carrot_man(&messages.state)?;
        let slots = Slots::from_messages(
            &messages.state,
            man,
            self.set_speed,
            speed_scale,
            (self.context.now_monotonic)(),
            self.debug_speed,
        )?;
        let hints = decel::cells(
            slots.reason,
            man.get_desired_source()
                .map_err(crate::Error::from)?
                .to_str()
                .map_err(crate::Error::from)?,
            decel,
            speed_scale,
            row.centers[0].is_none(),
        );
        for (slot, cell) in hints.into_iter().zip(row.centers) {
            let (Some(slot), Some((center, cell_width))) = (slot, cell) else {
                continue;
            };
            row.draw_hint(draw, center, cell_width, &slot)?;
        }
        if !slots.junction.is_empty() {
            let (center, span) = compact::junction_cell(x, mode_width);
            let size = fit(draw, &slots.junction, 19., span, 20.);
            common::styled(
                draw,
                &slots.junction,
                [center, y + 1.],
                size,
                LAVENDER,
                Anchor::CenterBottom,
            )?;
        }
        let gap = match self.context.params.integer("LongitudinalPersonality") {
            Ok(value) => i64::from(value) + 1,
            Err(_) => 8,
        };
        let gap = gap.to_string();
        let gap_center = [(x + width * 0.90).trunc(), (y + height * 0.82).trunc()];
        let gap_size = fit(draw, &gap, 28., 22., 35.);
        common::styled(draw, &gap, gap_center, gap_size, WHITE, Anchor::Center)?;
        let topic = messages
            .state
            .topic("carrotNavi")
            .map_err(crate::Error::from)?;
        let connected =
            topic.alive && topic.valid && messages::carrot_navi(&messages.state)?.get_connected();
        let remote = man
            .get_remote()
            .map_err(crate::Error::from)?
            .to_str()
            .map_err(crate::Error::from)?;
        let navigation = Navigation {
            vehicle_available: man.get_vehicle_navi_available(),
            external_active: crate::onroad::hud::presentation::external_connected(
                remote, connected,
            ),
            owner: man
                .get_navi_owner()
                .map_err(crate::Error::from)?
                .to_str()
                .map_err(crate::Error::from)?,
            lifecycle: man
                .get_navi_lifecycle()
                .map_err(crate::Error::from)?
                .to_str()
                .map_err(crate::Error::from)?,
        };
        if let Some(status) = navigation.status() {
            let left = (x + width * 0.60 - 26.)
                .trunc()
                .max(speed_x + speed_width + 7.);
            let span = gap_center[0] - 20. - left;
            draw_navigation(draw, status, [left, gap_center[1] - 3.], span)?;
        }
        drop(messages);
        let gear = common::gear(&self.context)?;
        let box_ = row.gear_rect(x, width);
        draw.rounded_segments(box_, 0.2, 8, color(0, 0, 0, 120), false)?;
        draw.rounded_outline(
            box_,
            RoundedOutline {
                roundness: 0.2,
                segments: 8,
                thickness: 3.0,
                color: GREEN,
            },
        )?;
        let gear_size = fit(draw, &gear, 44., 40., 52.);
        let measured = text_layout::measure(draw, Font::Display, &gear, gear_size, 0.0);
        paint::text(
            draw,
            Point {
                x: box_.x + (box_.width - measured.x) * 0.5,
                y: box_.y + (box_.height - measured.y) * 0.5,
            },
            paint::Text {
                value: &gear,
                font: Font::Display,
                size: gear_size,
                color: WHITE,
                spacing: 0.0,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_ui_framework::{draw::TextDraw, text::Measure};
    use std::collections::HashMap;

    // Record every pass of style::text, including the 8 outline offsets and shadow.
    #[derive(Default)]
    struct Recorder {
        scale: f64,
        ink: HashMap<String, [f32; 5]>,
        // style::text draws the colored pass last.
        colors: HashMap<String, u32>,
        images: Vec<ImageDraw>,
        scissor_calls: usize,
        pill: Option<Rect>,
        strokes: Vec<(Point, Point, f32)>,
    }

    impl Measure for Recorder {
        fn measure(&self, _: Font, text: &str, size: f32, _: f32) -> Point {
            // KaiGenGothicKR-Bold, 48 px atlas. The digits are tabular.
            let units: f32 = text
                .chars()
                .map(|c| match c {
                    '0'..='9' | 'a' => 28_f32,
                    'm' => 46.,
                    'r' => 20.,
                    'p' | 'u' => 30.,
                    'c' => 25.,
                    'e' | 'v' => 27.,
                    _ if c.is_ascii() => 32.,
                    _ => 48.,
                })
                .sum();
            Point {
                x: units * size / 48.,
                y: size,
            }
        }
    }

    impl Draw for Recorder {
        fn font_scale(&self) -> f64 {
            self.scale
        }
        fn text(&mut self, text: TextDraw<'_>) -> Result<(), Error> {
            let size = self.measure(text.font, text.text, text.size, text.spacing);
            self.colors.insert(text.text.to_owned(), text.color);
            let Point { x, y } = text.position;
            let b = self
                .ink
                .entry(text.text.to_owned())
                .or_insert([x, y, x, y, size.y]);
            b[0] = b[0].min(x);
            b[1] = b[1].min(y);
            b[2] = b[2].max(x + size.x);
            b[3] = b[3].max(y + size.y);
            Ok(())
        }
        fn rounded(&mut self, rect: Rect, _: f32, _: u32) -> Result<(), Error> {
            self.pill = Some(rect);
            Ok(())
        }
        fn line(&mut self, a: Point, b: Point, width: f32, _: u32) -> Result<(), Error> {
            self.strokes.push((a, b, width));
            Ok(())
        }
        fn rounded_outline(&mut self, _: Rect, _: RoundedOutline) -> Result<(), Error> {
            Ok(())
        }
        fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
            unreachable!()
        }
        fn image(&mut self, img: ImageDraw) -> Result<(), Error> {
            self.images.push(img);
            Ok(())
        }
        fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
            unreachable!()
        }
        fn scissor(&mut self, _: Option<Rect>) -> Result<(), Error> {
            self.scissor_calls += 1;
            Ok(())
        }
    }

    // No carState, selfdriveState or carrotMan needed to identify a plan mode.
    fn plan(mode: i32, valid: bool) -> openpilot_messaging::state::State {
        let mut packet = capnp::message::Builder::new_default();
        let mut event = packet.init_root::<openpilot_cereal::log_capnp::event::Builder>();
        event.set_valid(valid);
        event.set_log_mono_time(10_000_000_000);
        event.init_longitudinal_plan().set_my_driving_mode(mode);
        let mut sm =
            openpilot_messaging::state::State::new(&["longitudinalPlan"], Default::default())
                .unwrap();
        sm.update(10., &[capnp::serialize::write_message_to_words(&packet)])
            .unwrap();
        sm
    }

    #[test]
    fn plan_modes_match_localized_labels_and_colors() {
        for (id, ko, en, zh, tint) in [
            (1, "연비", "Eco", "经济", color(0, 255, 0, 255)),
            (2, "안전", "Safe", "安全", color(255, 165, 0, 255)),
            (3, "일반", "Normal", "普通", WHITE),
            (4, "고속", "Sport", "运动", color(255, 0, 0, 255)),
        ] {
            let sm = plan(id, true);
            for (language, label) in [
                ("ko", ko),
                ("ko-KR", ko),
                ("zh-CHS", zh),
                ("zh-CHT", zh),
                ("en", en),
                ("fr", en),
            ] {
                assert_eq!(
                    DriveMode::read(&sm, 10., language),
                    Some(DriveMode { label, tint })
                );
            }
        }
    }

    #[test]
    fn no_guessed_mode_for_unknown_invalid_or_expired_plans() {
        for id in [-1, 0, 5, 255] {
            assert_eq!(DriveMode::read(&plan(id, true), 10., "ko"), None);
        }
        assert_eq!(DriveMode::read(&plan(3, false), 10., "ko"), None);
        let sm = plan(4, true);
        assert!(DriveMode::read(&sm, 10.5, "ko").is_some());
        assert_eq!(DriveMode::read(&sm, 10.501, "ko"), None);
        assert_eq!(DriveMode::read(&sm, 9.99, "ko"), None);
    }

    #[test]
    fn mode_pill_clears_alerts_speed_hints_navigation_and_gear() -> Result<(), Error> {
        for (width, dx, dy) in [(536., 0., 0.), (510., 12., 9.), (460., 0., 0.)] {
            let rect = Rect {
                x: dx,
                y: dy,
                width: width - compact::RIGHT_GUTTER,
                height: 240.,
            };
            let row = SpeedRow::new(rect, 307., 115.);
            for scale in [1., 1.16, 1.242] {
                for lang in ["ko", "zh-CHS", "en"] {
                    let mut draw = Recorder {
                        scale,
                        ..Default::default()
                    };
                    let x = f64::from(dx) + 10.;
                    let y = f64::from(dy) + 115.;
                    for id in 1..=4 {
                        let mode = DriveMode::read(&plan(id, true), 10., lang).unwrap();
                        mode.draw(&mut draw, x, y)?;
                        let pill = draw.pill.unwrap();
                        let [l, t, r, b, _] = draw.ink[mode.label];
                        assert!(
                            l > pill.x
                                && t > pill.y
                                && r < pill.x + pill.width
                                && b < pill.y + pill.height
                        );
                    }
                    let pill = draw.pill.unwrap();
                    let right = pill.x + pill.width;
                    // Blinker gradient ends at 140, blind-spot at 200. Upper HUD
                    // (clock, Jetson, NOO) ends above the driver inset.
                    assert!(pill.y > dy + 200. && pill.y + pill.height <= dy + 240.);
                    assert!(
                        right < dx + 329. - 3. && f64::from(right) < compact::driver_inset(rect)[0]
                    );
                    for speed in ["0", "88", "123"] {
                        row.draw_current(&mut draw, speed, x, y)?;
                        assert!(draw.ink[speed][3] < pill.y);
                    }
                    row.draw_set(&mut draw, "100", 1.)?;
                    assert!(draw.ink["100"][0] > right);
                    for (cell, label) in row.centers.into_iter().zip(["cam", "Vturn"]) {
                        if let Some((center, span)) = cell {
                            row.draw_hint(
                                &mut draw,
                                center,
                                span,
                                &Slot {
                                    label: label.into(),
                                    value: "70".into(),
                                    color_mode: 3,
                                },
                            )?;
                            assert!(draw.ink[label][0] > right && draw.ink["70"][0] > right);
                        }
                    }
                    for label in ["vNAVI", "NAVI"] {
                        draw_navigation(
                            &mut draw,
                            (label, ColorMode::Vehicle),
                            [x + 158., y + 91.],
                            98.,
                        )?;
                        assert!(draw.ink[label][0] > right);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn long_road_stays_between_jetson_noo_and_speed_labels() -> Result<(), Error> {
        let rect = Rect {
            width: 536. - compact::RIGHT_GUTTER,
            height: 240.,
            ..Rect::default()
        };
        let row = SpeedRow::new(rect, 307., 115.);
        let road = "예시고속도로 중앙분기점 북쪽방향 진출로";
        let ratio = "SR: 13.8";
        for scale in [1.16, 1.242] {
            let mut draw = Recorder {
                scale,
                ..Default::default()
            };
            let badge = Rect {
                x: 248.,
                y: 8.,
                width: 216.,
                height: math::float(49. * scale + 14.),
            };
            let bottom = super::super::side::draw_jetson_diagnostics(
                &mut draw,
                rect,
                badge,
                235.,
                row.label_top(),
                ratio,
                road,
            )?;
            let (right, top) = compact::noo_corner(rect, bottom + 6., 32.);
            let sr = draw.ink[ratio];
            let name = draw.ink[road];
            assert!(sr[0] > 233. + 3. && sr[2] < name[0]);
            assert!(f64::from(name[2]) <= right - 82. - 6.);
            assert!(sr[1].min(name[1]) > badge.y + badge.height + 1.);
            assert!(f64::from(sr[3].max(name[3])) < (top - 2.).min(row.label_top() - 1.));
        }
        Ok(())
    }

    #[test]
    fn full_mici_hud_has_pairwise_disjoint_ink_including_both_lane_styles() -> Result<(), Error> {
        use super::super::side::{draw_jetson_diagnostics, LaneBadge};
        use crate::onroad::hud::{jetson::JetsonHud, noo::NooHud};
        let bounds = |r: Rect, stroke: f32| {
            [
                r.x - stroke,
                r.y - stroke,
                r.x + r.width + stroke,
                r.y + r.height + stroke,
            ]
        };
        let hud = Rect {
            x: 0.,
            y: 0.,
            width: 536. - compact::RIGHT_GUTTER,
            height: 240.,
        };
        let row = SpeedRow::new(hud, 307., 115.);
        for (index, confirmed, label) in [(1, true, "1/4차로"), (2, false, "2/4 추정")] {
            for scale in [1., 1.16, 1.242] {
                let mut draw = Recorder {
                    scale,
                    ..Default::default()
                };
                row.draw_current(&mut draw, "78", 10., 115.)?;
                row.draw_set(&mut draw, "123", 1.)?;
                let mode = DriveMode {
                    label: "일반",
                    tint: WHITE,
                };
                mode.draw(&mut draw, 10., 115.)?;
                let pill = draw.pill.unwrap();
                let (center, span) = compact::junction_cell(10., compact::MODE_WIDTH);
                let font = fit(&draw, "JC 120m", 19., span, 20.);
                common::styled(
                    &mut draw,
                    "JC 120m",
                    [center, 116.],
                    font,
                    LAVENDER,
                    Anchor::CenterBottom,
                )?;
                for (cell, (name, value)) in row
                    .centers
                    .iter()
                    .zip([("HDA section", "118"), ("Vturn", "139")])
                {
                    let (center, width) = cell.unwrap();
                    row.draw_hint(
                        &mut draw,
                        center,
                        width,
                        &Slot {
                            label: name.into(),
                            value: value.into(),
                            color_mode: 3,
                        },
                    )?;
                }
                // Clock and traffic use their maximum fitted widths, including
                // the outline and shadow. The Jetson panel uses the real painter.
                let mut jetson = JetsonHud::default();
                jetson.clock_edge = (324., 85.);
                let badge = jetson.paint_connected(
                    &mut draw,
                    hud,
                    false,
                    "jetSON N16 v8",
                    "Latency 49.9 ms",
                    GREEN,
                )?;
                let bottom = draw_jetson_diagnostics(
                    &mut draw,
                    hud,
                    badge,
                    215.,
                    row.label_top(),
                    "SR: 13.8",
                    "예시고속도로 진출로",
                )?;
                let lane = LaneBadge {
                    index,
                    count: 4,
                    confirmed,
                };
                lane.paint(&mut draw, hud, Some(badge))?;
                let slot = compact::lane_slot(hud).unwrap();
                let [l, t, r, b] = bounds(slot, 0.);
                assert_eq!([l, t, r, b], [382., 74., 464., 98.]);
                assert_eq!(draw.strokes.len() == 4, confirmed);
                for &(start, end, width) in &draw.strokes {
                    for p in [start, end] {
                        assert!(
                            p.x - width / 2. >= l
                                && p.x + width / 2. <= r
                                && p.y - width / 2. >= t
                                && p.y + width / 2. <= b
                        );
                    }
                }
                let [x, y, right, base, _] = draw.ink[label];
                assert!(x > l && y > t && right < r && base < b);
                let mut noo = NooHud::default();
                noo.state = Some(openpilot_mapsd::noo::State::Active);
                noo.paint(&mut draw, hud, Some(badge), false, Some(bottom))?;
                let mut boxes = vec![
                    // Clipped envelope of the 100x50 lane icon and the
                    // steering wheel at full scale and any rotation.
                    ("wheel", [0., 0., 97., 97.]),
                    ("clock", [97., 3., 218., 54.]),
                    ("date", [97., 54., 218., 85.]),
                    ("traffic", [225., 18., 327., 68.]),
                    ("jetson", bounds(badge, 1.)),
                    ("lane", bounds(slot, 0.)),
                    ("noo", bounds(draw.pill.unwrap(), 2.)),
                    ("dm", [382., 144., 466., 228.]),
                    ("gear", bounds(row.gear_rect(10., 307.), 3.)),
                    ("mode", bounds(pill, 0.)),
                ];
                for key in [
                    "78",
                    "123",
                    "JC 120m",
                    "HDA section",
                    "118",
                    "Vturn",
                    "139",
                    "SR: 13.8",
                    "예시고속도로 진출로",
                ] {
                    let [l, t, r, b, _] = draw.ink[key];
                    boxes.push((key, [l, t, r, b]));
                }
                for (i, (a, [l, t, r, b])) in boxes.iter().copied().enumerate() {
                    assert!(l >= 0. && t >= 0. && r <= 536. && b <= 240., "{a}");
                    for &(name, [x, y, end, base]) in &boxes[..i] {
                        assert!(
                            r <= x || end <= l || b <= y || base <= t,
                            "{a} overlaps {name} at {scale}: {boxes:?}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn narrow_or_short_viewport_never_moves_lane_badge_over_speed() {
        for (width, height) in [(475., 240.), (476., 239.), (410., 200.)] {
            assert!(compact::lane_slot(Rect {
                x: 0.,
                y: 0.,
                width,
                height
            })
            .is_none());
        }
    }

    #[test]
    fn narrow_row_keeps_one_deceleration_cell_only_when_it_fits() -> Result<(), Error> {
        let mut rect = Rect {
            width: 440.,
            height: 240.,
            ..Rect::default()
        };
        let row = SpeedRow::new(rect, 307., 115.);
        assert!(row.centers[0].is_none());
        let mut draw = Recorder {
            scale: 1.242,
            ..Default::default()
        };
        row.draw_set(&mut draw, "123", 1.)?;
        let (center, cell_width) = row.centers[1].unwrap();
        row.draw_hint(
            &mut draw,
            center,
            cell_width,
            &Slot {
                label: "Ramp".into(),
                value: "60".into(),
                color_mode: 3,
            },
        )?;
        let [dm_left, ..] = compact::driver_inset(rect);
        for text in ["Ramp", "60"] {
            assert!(draw.ink["123"][2] < draw.ink[text][0]);
            assert!(f64::from(draw.ink[text][2]) < dm_left);
        }
        rect.width = 400.;
        assert_eq!(SpeedRow::new(rect, 307., 115.).centers, [None, None]);
        Ok(())
    }

    #[test]
    fn cruise_arc_crop_centers_above_set_speed_without_scissor_or_junction_overlap(
    ) -> Result<(), Error> {
        let rect = Rect {
            width: 536. - compact::RIGHT_GUTTER,
            height: 240.,
            ..Rect::default()
        };
        let row = SpeedRow::new(rect, 307., 115.);
        let texture = Texture {
            id: 1,
            width: 307.,
            height: 115.,
        };
        let mut draw = Recorder {
            scale: 1.242,
            ..Default::default()
        };
        row.draw_speed_bg(&mut draw, texture, 10., 115.)?;
        assert_eq!(draw.scissor_calls, 0);
        assert_eq!(draw.images.len(), 2);
        let swirl = &draw.images[0];
        assert!((swirl.source.y - 40.).abs() < 0.01);
        assert!((swirl.destination.x - 10.).abs() < 0.01);
        assert!((swirl.destination.y - 155.).abs() < 0.01);
        let arc = &draw.images[1];
        assert!((arc.source.x - ARC_SRC_X as f32).abs() < 0.01);
        let arc_center = f64::from(arc.destination.x + arc.destination.width / 2.);
        assert!((arc_center - row.cruise_x).abs() < 0.01);
        // Junction text is drawn with Anchor::CenterBottom at y + 1 (116).
        let arc_y = f64::from(arc.destination.y);
        assert!((arc_y - 116.).abs() < 0.01);
        // Cruise set speed sits below the visible green arc (src y=0..16 -> 116..132).
        row.draw_set(&mut draw, "100", 0.)?;
        let cruise = draw.ink["100"];
        assert!(f64::from(cruise[1]) >= arc_y + 16. - 1.5);
        Ok(())
    }

    #[test]
    fn vehicle_and_external_navigation_differ_only_in_color() -> Result<(), Error> {
        let status = |vehicle: bool| {
            Navigation {
                vehicle_available: vehicle,
                external_active: !vehicle,
                owner: "",
                lifecycle: "",
            }
            .status()
            .unwrap()
        };
        for (scale, left) in [(1.16, 168.), (1.242, 168.), (1.242, 172.)] {
            let mut draw = Recorder {
                scale,
                ..Default::default()
            };
            // Left moves only with the current speed, never with the label.
            for vehicle in [true, false] {
                draw_navigation(&mut draw, status(vehicle), [left, 206.], 266. - left)?;
            }
            let [vehicle, external] = ["vNAVI", "NAVI"].map(|label| draw.ink[label]);
            assert_eq!(vehicle[..2], external[..2]);
            assert_eq!((vehicle[3], vehicle[4]), (external[3], external[4]));
            assert!(f64::from(vehicle[2]) < 266. + 4.);
            assert_eq!(draw.colors["vNAVI"], LAVENDER);
            assert_eq!(draw.colors["NAVI"], ORANGE);
        }

        // The same for a limit from either navigation, alone beside the set speed.
        let rect = Rect {
            width: 536. - compact::RIGHT_GUTTER,
            height: 240.,
            ..Rect::default()
        };
        let row = SpeedRow::new(rect, 307., 115.);
        let (center, width) = row.centers[0].unwrap();
        // 6 px clears the 3 px shadow of the widest set speed. Do not drift right.
        let gap = center - width / 2. - (row.cruise_x + compact::CRUISE_WIDTH / 2.);
        assert!((5. ..=6.).contains(&gap), "{gap}");
        for label in ["Ramp", "Curve", "Turn", "Vturn", "cam"] {
            let [vehicle, external] = [ColorMode::Vehicle, ColorMode::External].map(|mode| {
                let mut draw = Recorder {
                    scale: 1.242,
                    ..Default::default()
                };
                row.draw_set(&mut draw, "100", 1.).unwrap();
                // The stock camera reaches cells with its provider prefix.
                let stock_camera = label == "cam" && mode == ColorMode::Vehicle;
                let slot = Slot {
                    label: if stock_camera { "HDA cam" } else { label }.into(),
                    value: "60".into(),
                    color_mode: mode.code(),
                };
                let [slot, _] = decel::cells(Some(slot), "cam", None, 1., false);
                row.draw_hint(&mut draw, center, width, &slot.unwrap())
                    .unwrap();
                assert!(draw.ink["100"][2] < draw.ink[label][0].min(draw.ink["60"][0]));
                assert!(draw.ink[label][4] >= 18., "{label}");
                draw
            });
            for text in [label, "60"] {
                assert_eq!(vehicle.ink[text], external.ink[text]);
                assert_eq!(vehicle.colors[text], LAVENDER);
                assert_eq!(external.colors[text], ORANGE);
            }
        }
        Ok(())
    }

    #[test]
    fn full_size_hints_clear_cruise_junction_dm_and_gear_including_outlines() -> Result<(), Error> {
        for (x, y, scale) in [(0., 0., 1.16), (12., 9., 1.242)] {
            let rect = Rect {
                x,
                y,
                width: 536. - compact::RIGHT_GUTTER,
                height: 240.,
            };
            let row = SpeedRow::new(rect, 307., 115.);
            let centers = row.centers.map(Option::unwrap);
            let [dm_left, _, _, _] = compact::driver_inset(rect);
            let (noo_right, _) = compact::noo_corner(rect, 120., 38.);
            for (set, labels, values, pulse) in [
                ("90", ["cam", "Ramp"], ["70", "62"], 0.),
                ("90", ["cam", "Curve"], ["70", "62"], 1.),
                ("123", ["HDA section", "Vturn"], ["118", "139"], 0.),
                ("188", ["N school", "Curve"], ["108", "145"], 1.),
                ("100", ["cam", "Vturn"], ["80", "70"], 1.),
                ("120", ["HDA section", "Turn"], ["108", "35"], 1.),
            ] {
                let mut draw = Recorder {
                    scale,
                    ..Default::default()
                };
                row.draw_set(&mut draw, set, pulse)?;
                let cruise = draw.ink[set];
                let current_left = f64::from(x) + 28.;
                assert!(current_left + row.current_width(current_left) + 3. < f64::from(cruise[0]));
                assert!(cruise[1] > y + 116. + 3.);
                let mut right = cruise[2];
                for (i, (center, cell_width)) in centers.into_iter().enumerate() {
                    let slot = Slot {
                        label: labels[i].into(),
                        value: values[i].into(),
                        color_mode: 3,
                    };
                    row.draw_hint(&mut draw, center, cell_width, &slot)?;
                    let label = draw.ink[labels[i]];
                    let value = draw.ink[values[i]];
                    assert!(right < label[0].min(value[0]));
                    assert!(label[3] < value[1], "{} vs {}", label[3], value[1]);
                    assert!(
                        f64::from(value[3]) < row.gear_y - 3.,
                        "{} vs {}",
                        value[3],
                        row.gear_y - 3.
                    );
                    assert!(value[3] < y + 209. - 35. / 2. - 1.);
                    right = label[2].max(value[2]);
                    if values[i].len() == 2 {
                        assert!((value[4] - SPEED_HEIGHT as f32).abs() < 0.01);
                        assert!(label[4] >= 18.);
                        if pulse == 0. {
                            assert!((cruise[4] - value[4]).abs() < 0.01);
                        }
                    }
                    if matches!(labels[i], "Ramp" | "Curve" | "Vturn" | "Turn") {
                        assert!(label[4] >= 20., "{} label size {}", labels[i], label[4]);
                    }
                }
                assert!(f64::from(right) < (dm_left - 2.).min(noo_right - 80. - 2.));
            }
        }
        Ok(())
    }
}
