//! The NOO badge beside the driving model's badge (C3 and C4).
use crate::{context::Context, onroad::model_renderer::math, paint::color, state::messages};
use openpilot_jetlink::status;
use openpilot_mapsd::noo::{self, Badge, Tracker};
use openpilot_ui_framework::{
    draw::{Draw, RoundedOutline},
    geometry::{Point, Rect},
    text::Font,
    text_layout, Error,
};
use std::path::Path;

#[derive(Default)]
pub(crate) struct NooHud {
    tracker: Tracker,
    pub state: Option<Badge>,
}

impl NooHud {
    pub fn refresh(&mut self, context: &Context) {
        let now = (context.now_monotonic)();
        let egpu = context.ui.borrow().slow.usbgpu_active;
        let sm = context.messages.borrow();
        let guided = messages::carrot_man(&sm.state).is_ok_and(|man| man.get_n_go_pos_dist() > 0);
        self.state = self
            .tracker
            .read(
                now,
                || egpu || status::noo_model_active(Path::new(status::MODEL_STATUS), now),
                guided,
            )
            .map(|legacy| {
                let connection = messages::model(&sm.state).ok().and_then(|model| {
                    let action = model.get_action().ok()?;
                    (sm.state.topic("modelV2").ok()?.fresh(now, 0.15)
                        && action.get_noo_map_used()
                        && action.get_noo_guidance_key() != 0
                        && action.get_noo_expires_mono_time() > (now * 1e9) as u64)
                        .then(|| openpilot_messaging::parallax::Session::read(model))?
                        .map(|session| session.connection)
                });
                noo::badge(now, legacy, Some(connection.unwrap_or_default())).0
            });
    }

    /// Left of the model badge on C3. Above the reserved DM inset on C4.
    pub fn paint(
        &self,
        draw: &mut dyn Draw,
        rect: Rect,
        model: Option<Rect>,
        big: bool,
        jetson_bottom: Option<f64>,
    ) -> Result<(), Error> {
        let Some(state) = self.state else {
            return Ok(());
        };
        let (font_size, pad_x, pad_y, gap) = if big {
            (38.0, 18.0, 8.0, 14.0)
        } else {
            (22.0, 10.0, 5.0, 6.0)
        };
        let text = state.text();
        let font_size = if big {
            font_size
        } else {
            let measured = text_layout::measure(draw, Font::SemiBold, text, font_size, 0.);
            let available = super::compact::driver_inset(rect)[2] - 4. - 2. * pad_x;
            let height_limit = if super::compact::lane_slot(rect).is_some() {
                22. / f64::from(measured.y).max(1.)
            } else {
                1.
            };
            font_size
                * (available / f64::from(measured.x).max(1.))
                    .min(height_limit)
                    .min(1.)
        };
        let size = text_layout::measure(draw, Font::SemiBold, text, font_size, 0.0);
        let (width, height) = (
            f64::from(size.x) + pad_x * 2.0,
            f64::from(size.y) + pad_y * 2.0,
        );
        let edge = f64::from(rect.x) + f64::from(rect.width);
        let corner = f64::from(rect.y) + if big { 24.0 } else { 12.0 };
        let (right, top) = if big {
            match (model, jetson_bottom) {
                (_, Some(bottom)) => (edge - 246., bottom + gap),
                (Some(model), _) => (f64::from(model.x) - gap, f64::from(model.y)),
                _ => (edge - 246., corner),
            }
        } else {
            let bottom = jetson_bottom.or_else(|| {
                model
                    .filter(|model| f64::from(model.y) < corner + height + gap)
                    .map(|model| f64::from(model.y) + f64::from(model.height))
            });
            super::compact::noo_corner(rect, bottom.map_or(corner, |y| y + gap), height)
        };
        let badge = Rect {
            x: math::float(right - width),
            y: math::float(top),
            width: math::float(width),
            height: math::float(height),
        };
        let dark = color(0, 0, 0, 150);
        let (fill, tint) = match state {
            Badge::Model => (color(0, 200, 70, 235), color(0, 0, 0, 255)),
            Badge::Stock => (dark, color(192, 140, 255, 255)),
            Badge::Released => (dark, color(255, 186, 65, 255)),
            Badge::Waiting => (dark, color(255, 255, 255, 210)),
            Badge::NoMap => (dark, color(255, 165, 0, 230)),
        };
        draw.rounded_segments(badge, 0.35, 8, fill, false)?;
        draw.rounded_outline(
            badge,
            RoundedOutline {
                roundness: 0.35,
                segments: 8,
                thickness: if big { 3.0 } else { 2.0 },
                color: if state == Badge::Model { fill } else { tint },
            },
        )?;
        crate::paint::text(
            draw,
            Point {
                x: math::float(f64::from(badge.x) + pad_x),
                y: math::float(f64::from(badge.y) + pad_y),
            },
            crate::paint::Text {
                value: text,
                font: Font::SemiBold,
                size: font_size,
                spacing: 0.0,
                color: tint,
            },
        )
    }
}
