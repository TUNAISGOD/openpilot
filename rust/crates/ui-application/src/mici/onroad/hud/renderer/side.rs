use super::*;
use crate::onroad::model_renderer::math;
use crate::{
    onroad::hud::{
        compact,
        slots::fit,
        style::{self, Anchor, Text},
    },
    paint::color,
    params::Read,
};
use chrono::Datelike;
use openpilot_ui_framework::{
    geometry::{Point, Rect},
    text::Font,
    text_layout,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LaneBadge {
    pub(super) index: i8,
    pub(super) count: i8,
    pub(super) confirmed: bool,
}

impl LaneBadge {
    pub(super) fn read(context: &Context) -> Option<Self> {
        use openpilot_cereal::log_capnp::event;
        let sm = context.messages.borrow();
        let topic = sm.state.topic("nooAux").ok()?;
        let now = (context.now_monotonic)();
        if !topic.seen || !(0. ..=0.25).contains(&(now - topic.log_mono_time as f64 * 1e-9)) {
            return None;
        }
        let event::NooAux(Ok(lanes)) = topic.event().ok()?.which().ok()? else {
            return None;
        };
        let (index, count) = (lanes.get_lane_index(), lanes.get_map_lane_count());
        (lanes.get_lane_valid()
            && (1..=count).contains(&index)
            && matches!(lanes.get_lane_confidence(), 1 | 2))
        .then_some(Self {
            index,
            count,
            confirmed: lanes.get_lane_confidence() == 2,
        })
    }

    pub(super) fn paint(
        self,
        draw: &mut dyn Draw,
        rect: Rect,
        model: Option<Rect>,
    ) -> Result<(), Error> {
        let Some(slot) = compact::lane_slot(rect) else {
            return Ok(());
        };
        if model.is_some_and(|r| r.y + r.height + 2. >= slot.y) {
            return Ok(());
        }
        let (tint, suffix) = if self.confirmed {
            (color(48, 255, 221, 255), "차로")
        } else {
            (color(255, 190, 64, 255), " 추정")
        };
        let label = format!("{}/{}{}", self.index, self.count, suffix);
        draw.rounded(slot, 0.25, color(0, 0, 0, 195))?;
        // Strokes are inset so the occupied rectangle is exactly the slot.
        for (x, y, dx, dy) in [
            (1., 1., 80., 0.),
            (1., 23., 80., 0.),
            (1., 1., 0., 22.),
            (81., 1., 0., 22.),
        ] {
            let length: f32 = dx + dy;
            let point = |t: f32| Point {
                x: slot.x + x + dx * t / length,
                y: slot.y + y + dy * t / length,
            };
            let mut at = 0.;
            while at < length {
                let end = if self.confirmed {
                    length
                } else {
                    (at + 5_f32).min(length)
                };
                draw.line(point(at), point(end), 2., tint)?;
                at = end + 3.;
            }
        }
        let size = fit(draw, &label, 17., 74., 18.);
        style::text(
            draw,
            Text {
                value: &label,
                position: [
                    f64::from(slot.x + slot.width / 2.),
                    f64::from(slot.y + slot.height / 2.),
                ],
                size,
                font: Font::Display,
                color: tint,
                anchor: Anchor::Center,
                border: 0.,
                shadow: 0.,
                y_offset: 0.,
            },
        )
    }
}

// SR and the road share the strip between Jetson and the speed labels.
// Reserve the full NOO height even if its measured width makes it shrink.
pub(super) fn draw_jetson_diagnostics(
    draw: &mut dyn Draw,
    rect: Rect,
    badge: Rect,
    clock_right: f64,
    label_top: f64,
    ratio: &str,
    road: &str,
) -> Result<f64, Error> {
    let [noo_left, ..] = compact::driver_inset(rect);
    let mut left = (f64::from(rect.x) + 240.).max(clock_right + 6.);
    let top = (f64::from(badge.y) + f64::from(badge.height) + 3.).max(f64::from(rect.y) + 74.);
    let right = noo_left - 7.; // Include the 1 px text outline in the 6 px clearance.
    let bottom = label_top - 4.;
    if right - left < 24. || bottom - top < 5. {
        return Ok(bottom);
    }
    let height = (bottom - top).max(1.);
    let ratio_width = (right - left) * 0.4;
    for (text, width) in [(ratio, ratio_width), (road, right - left)] {
        if text.is_empty() {
            continue;
        }
        let font = fit(draw, text, 16., width.min(right - left).max(1.), height);
        let size = text_layout::measure(draw, Font::Display, text, font, 0.);
        style::text(
            draw,
            Text {
                value: text,
                position: [left, top + height / 2.],
                size: font,
                font: Font::Display,
                color: color(255, 255, 255, 210),
                anchor: Anchor::LeftCenter,
                border: 1.,
                shadow: 1.,
                y_offset: 0.,
            },
        )?;
        left += f64::from(size.x) + 8.;
    }
    Ok(bottom)
}

impl Hud {
    pub(super) fn side(
        &mut self,
        draw: &mut dyn Draw,
        wheel: Texture,
        position: [f64; 2],
    ) -> Result<(bool, f64, f64, f64), Error> {
        let [x, y] = position;
        // The wide wheel-lane icon reaches x+50. Leave room for the
        // outline while keeping the clock's right edge at or before 215.
        let time_x = x + f64::from(wheel.width) + 5.0;
        let mut right = time_x;
        let ui = self.context.ui.borrow();
        let date_mode = ui.slow.show_date_time;
        drop(ui);
        let now = (self.context.now_wall)();
        let weekdays = ["월", "화", "수", "목", "금", "토", "일"];
        let day = usize::try_from(now.weekday().num_days_from_monday())
            .map_err(|_| Error::Contract("HUD weekday"))?;
        let date = format!("{}({})", now.format("%m-%d"), weekdays[day]);
        let time = now.format("%H:%M").to_string();
        let mut bottom = y;
        match date_mode {
            1 => {
                let time_font = fit(
                    draw,
                    &time,
                    (f64::from(wheel.height) * 1.05).trunc(),
                    117.,
                    46.,
                );
                let date_font = fit(draw, &date, 30., 117., 26.);
                let time_size = text_layout::measure(draw, Font::Display, &time, time_font, 0.0);
                let date_size = text_layout::measure(draw, Font::Display, &date, date_font, 0.0);
                let gap = 5.;
                let total = f64::from(time_size.y) + gap + f64::from(date_size.y);
                let base_y = y - total / 2.0;
                let width = f64::from(time_size.x.max(date_size.x));
                common::styled(
                    draw,
                    &time,
                    [time_x + (width - f64::from(time_size.x)) / 2.0, base_y],
                    time_font,
                    color(255, 255, 255, 235),
                    Anchor::LeftTop,
                )?;
                common::styled(
                    draw,
                    &date,
                    [
                        time_x + (width - f64::from(date_size.x)) / 2.0,
                        base_y + f64::from(time_size.y) + gap,
                    ],
                    date_font,
                    color(255, 255, 255, 220),
                    Anchor::LeftTop,
                )?;
                bottom = base_y + total;
                right = time_x + width;
            }
            2 | 3 => {
                let (text, size, tint) = if date_mode == 2 {
                    (
                        &time,
                        (f64::from(wheel.height) * 1.1).trunc(),
                        color(255, 255, 255, 235),
                    )
                } else {
                    (
                        &date,
                        (f64::from(wheel.height) * 0.72).trunc(),
                        color(255, 255, 255, 220),
                    )
                };
                let size = fit(draw, text, size, 117., 72.);
                let measured = text_layout::measure(draw, Font::Display, text, size, 0.0);
                common::styled(
                    draw,
                    text,
                    [time_x, y - f64::from(measured.y) / 2.0],
                    size,
                    tint,
                    Anchor::LeftTop,
                )?;
                bottom = y + f64::from(measured.y) / 2.0;
                right = time_x + f64::from(measured.x);
            }
            _ => {}
        }
        self.jetson.clock_edge = (right, bottom);
        let traffic_right = self.traffic(draw, [(right + 12.0).trunc(), y.trunc()])?;
        if let Some(edge) = traffic_right {
            self.jetson.clock_edge.0 = self.jetson.clock_edge.0.max(edge);
        }
        Ok((traffic_right.is_some(), right, y, f64::from(wheel.height)))
    }
    /// Returns the bottom of the diagnostics attached to the Jetson badge.
    pub(super) fn draw_debug_info(
        &self,
        draw: &mut dyn Draw,
        traffic_drawn: bool,
        clock_right: f64,
        wheel_y: f64,
        wheel_height: f64,
        label_top: f64,
    ) -> Result<Option<f64>, Error> {
        let debug = self.context.ui.borrow().slow.show_debug_ui;
        if (traffic_drawn && self.jetson.last_badge.is_none()) || debug == 0 {
            return Ok(None);
        }
        let messages = self.context.messages.borrow();
        let temps = messages::device_state(&messages.state)?
            .get_cpu_temp_c()
            .map_err(crate::Error::from)?;
        let cpu = if temps.is_empty() {
            "CPU: --".into()
        } else {
            format!(
                "CPU: {:.0}",
                temps.iter().map(f64::from).sum::<f64>() / f64::from(temps.len())
            )
        };
        let ratio = format!(
            "SR: {:.1}",
            messages::live_parameters(&messages.state)?.get_steer_ratio()
        );
        let road = messages::carrot_man(&messages.state)?
            .get_sz_pos_road_name()
            .map_err(crate::Error::from)?
            .to_str()
            .map_err(crate::Error::from)?;
        if let Some(badge) = self.jetson.last_badge {
            return draw_jetson_diagnostics(
                draw,
                self.state.rect,
                badge,
                clock_right,
                label_top,
                &ratio,
                road,
            )
            .map(Some);
        }
        let font = ((wheel_height * 1.1).trunc() * 0.33).trunc().max(18.0);
        let [dm_left, ..] = compact::driver_inset(self.state.rect);
        let left = clock_right + 25.;
        let width = (dm_left - left - 7.).max(1.);
        let sizes = [&cpu, &ratio, road]
            .map(|text| text_layout::measure(draw, Font::Display, text, font, 0.0));
        let gap = (font * 0.15).trunc().max(4.0);
        let total = f64::from(sizes[0].y)
            + gap
            + f64::from(sizes[1].y)
            + if road.is_empty() {
                0.0
            } else {
                gap + f64::from(sizes[2].y)
            };
        let mut line_y = wheel_y - total / 2.0;
        for (text, size) in [&cpu, &ratio, road].into_iter().zip(sizes) {
            if !text.is_empty() {
                let font = font * (width / f64::from(size.x).max(1.)).min(1.);
                style::text(
                    draw,
                    Text {
                        value: text,
                        position: [left, line_y],
                        size: font,
                        font: Font::Display,
                        color: color(255, 255, 255, 210),
                        anchor: Anchor::LeftTop,
                        border: 1.0,
                        shadow: 1.0,
                        y_offset: 0.0,
                    },
                )?;
                line_y += f64::from(size.y) + gap;
            }
        }
        Ok(None)
    }
    pub(super) fn traffic_info(&self) -> Result<Option<TrafficInfo>, crate::Error> {
        if crate::signal_status::Status::from_messages(&self.context.messages.borrow().state)?
            .paused
        {
            return Ok(Some(("paused".into(), "0".into(), None)));
        }
        if self.debug_traffic {
            let stamps: [f64; 5] = std::array::from_fn(|_| (self.context.now_monotonic)());
            let now = (self.context.now_monotonic)();
            let index = math::integer((now / 2.0).floor())?.rem_euclid(5);
            let (lamp, remain) = match index {
                0 => ("red", "13"),
                1 => ("green", "8"),
                2 => ("left", "7"),
                3 => ("right", "5"),
                _ => ("uturn", "4"),
            };
            return Ok(Some((
                lamp.into(),
                remain.into(),
                Some(stamps[index as usize]),
            )));
        }
        let Some(raw) = self.context.memory.bytes("TrafficLight")? else {
            return Ok(None);
        };
        use openpilot_logmessaged::{JsonValue, JsonView};
        let Some(value) = std::str::from_utf8(&raw)
            .ok()
            .and_then(|raw| JsonValue::parse(raw).ok())
        else {
            return Ok(None);
        };
        let Some(lamp) = value.get("lamp").and_then(|value| value.to_utf8()) else {
            return Ok(None);
        };
        let lamp = openpilot_ui_framework::text::trim(&lamp);
        if !matches!(lamp, "red" | "green" | "left" | "right" | "uturn") {
            return Ok(None);
        }
        let remain = value
            .get("remain")
            .map_or(Some("0".into()), |value| match value.view() {
                JsonView::Text(_) => crate::params::typed::integer_text(&value.to_utf8()?),
                JsonView::Bool(value) => Some(i32::from(value).to_string()),
                JsonView::Integer(value) => Some(value.to_owned()),
                JsonView::Float(value) if value.is_finite() => {
                    Some(format!("{:.0}", value.trunc()))
                }
                JsonView::Null | JsonView::Float(_) | JsonView::Array(_) | JsonView::Object(_) => {
                    None
                }
            });
        let Some(remain) = remain.filter(|value| value != "0" && !value.starts_with('-')) else {
            return Ok(None);
        };
        let timestamp = value
            .get("ts")
            .map_or(Some(0.0), |value| match value.view() {
                JsonView::Text(_) => openpilot_hardware_info::parse_float(&value.to_utf8()?).ok(),
                JsonView::Bool(value) => Some(f64::from(value)),
                JsonView::Integer(value) => {
                    value.parse::<f64>().ok().filter(|value| value.is_finite())
                }
                JsonView::Float(value) => Some(value),
                JsonView::Null | JsonView::Array(_) | JsonView::Object(_) => None,
            });
        let Some(timestamp) = timestamp else {
            return Ok(None);
        };
        if timestamp > 0.0 && (self.context.now_monotonic)() - timestamp > 2.5 {
            return Ok(None);
        }
        Ok(Some((lamp.into(), remain.to_string(), None)))
    }
    fn traffic(&self, draw: &mut dyn Draw, position: [f64; 2]) -> Result<Option<f64>, Error> {
        let Some((lamp, remain, _)) = &self.traffic else {
            return Ok(None);
        };
        let [x, y] = position;
        if lamp == "paused" {
            crate::signal_status::draw_pause(draw, x + 24., y, 24.)?;
            return Ok(Some(x + 48.0));
        }
        let center = Point {
            x: math::float(x + 24.0),
            y: math::float(y),
        };
        match lamp.as_str() {
            "red" | "green" => {
                draw.circle(
                    center,
                    24.0,
                    if lamp == "red" {
                        color(255, 70, 70, 245)
                    } else {
                        color(0, 220, 80, 245)
                    },
                )?;
                draw.circle_lines(
                    (math::integer(x + 24.0)?, math::integer(y)?),
                    24.0,
                    color(255, 255, 255, 220),
                )?;
            }
            "left" | "right" | "uturn" => {
                let (text, tint) = match lamp.as_str() {
                    "left" => ("<-", color(0, 255, 100, 240)),
                    "right" => ("->", color(0, 255, 100, 240)),
                    _ => ("U", color(255, 220, 80, 240)),
                };
                let size = fit(draw, text, 48., 44., 44.);
                style::text(
                    draw,
                    Text {
                        value: text,
                        position: [x + 24.0, y],
                        size,
                        font: Font::Display,
                        color: tint,
                        anchor: Anchor::Center,
                        border: 1.0,
                        shadow: 3.0,
                        y_offset: 0.0,
                    },
                )?;
            }
            _ => return Ok(None),
        }
        let font = fit(draw, remain, 28., 44., 36.);
        let size = text_layout::measure(draw, Font::Display, remain, font, 0.0);
        style::text(
            draw,
            Text {
                value: remain,
                position: [x + 24.0 + 24.0 + 5.0, (y - f64::from(size.y) / 2.0).trunc()],
                size: font,
                font: Font::Display,
                color: color(255, 255, 255, 235),
                anchor: Anchor::LeftTop,
                border: 1.0,
                shadow: 3.0,
                y_offset: 0.0,
            },
        )?;
        Ok(Some(x + 24.0 + 24.0 + 5.0 + f64::from(size.x)))
    }
}
