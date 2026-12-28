//! 맨 아랫줄의 기어와 주행모드(연비·안전·일반·고속).

use model::{CarrotCruiseState, DrivingMode};
use scene::{Painter, Rect, Rgba};

use crate::layout::SpeedBlock;
use crate::tokens::font::weight;
use crate::{Look, Ui, tokens};

pub fn resolve(ui: &Ui<'_>) -> (&'static str, Rgba) {
    let t = tokens::drive_mode::get(ui.device);
    let car = &ui.now.car;
    if pill(ui).is_some() {
        return (car.driving_mode.map_or("", |mode| ui.words.mode(mode)), t.mode);
    }
    match car.carrot_cruise_state {
        CarrotCruiseState::Active => ("CARROT", t.carrot),
        CarrotCruiseState::Cruise => ("CRUISE", t.carrot),
        // 기다리는 동안에는 색을 넣지 않아 아직 쓰지 않는 것을 알린다.
        CarrotCruiseState::Waiting => ("CARROT", t.mode),
        CarrotCruiseState::None => (car.driving_mode.map_or("", |mode| ui.words.mode(mode)), t.mode),
    }
}

/// TUNA 의 모드 배지 색. 연비 녹 · 안전 주황 · 일반 흰 · 고속 빨강
pub fn pill(ui: &Ui<'_>) -> Option<Rgba> {
    ui.now.tuna.as_ref()?;
    Some(match ui.now.car.driving_mode? {
        DrivingMode::Eco => Rgba::hex(0x35D07F),
        DrivingMode::Safe => Rgba::hex(0xFFA51F),
        DrivingMode::Normal => Rgba::hex(0xF7F5F2),
        DrivingMode::High => Rgba::hex(0xFF4B4B),
    })
}

/// 넓은 화면의 모드 배지 옆에 적는 당근 크루즈 상태. C4 는 위쪽 셋째 줄에 있다.
pub fn carrot(ui: &Ui<'_>) -> Option<(&'static str, Rgba)> {
    use crate::status::tuna_panel::GREEN;
    pill(ui).filter(|_| ui.is_c3())?;
    match ui.now.car.carrot_cruise_state {
        CarrotCruiseState::Active => Some(("Carrot", GREEN)),
        CarrotCruiseState::Cruise => Some(("CRUISE", GREEN)),
        CarrotCruiseState::Waiting => Some(("Carrot", Rgba::hex(0xB5B0A8))),
        CarrotCruiseState::None => None,
    }
}

const CARROT_GAP: f32 = 22.0;
/// 모드 글자에 견준 크기
const CARROT_SIZE: f32 = 0.8;

/// 상태 글자가 모드 배지 뒤로 더 쓰는 폭.
pub fn carrot_width(ui: &Ui<'_>, size: f32) -> f32 {
    let width = |(text, _)| ui.text_width(text, size * CARROT_SIZE, weight::TEXT) + CARROT_GAP;
    carrot(ui).map_or(0.0, width)
}

pub fn draw(ui: &Ui<'_>, block: &SpeedBlock, p: &mut Painter<'_>) {
    let gear = &block.gear;
    ui.text(p, &gear.text, gear.x, gear.y, Look::value(gear.size, gear.color));
    let mode = &block.mode;
    if let Some(color) = pill(ui).filter(|_| !mode.text.is_empty()) {
        let rect = Rect::new(mode.x - 5.0, mode.y - mode.size * 0.86, mode.w + 10.0, mode.size * 1.08);
        p.fill_rounded(rect, 6.0, color);
        ui.text(p, &mode.text, mode.x, mode.y, Look::text(mode.size, Rgba::hex(0x101010)).plain());
        if let Some((text, color)) = carrot(ui) {
            let x = mode.right() + CARROT_GAP;
            ui.text(p, text, x, mode.y, Look::text(mode.size * CARROT_SIZE, color));
        }
        return;
    }
    ui.text(p, &mode.text, mode.x, mode.y, Look::text(mode.size, mode.color));
}
