//! TUNA-RUST 표시(C4). 젯슨 모델 · 지연 · 온도, 콤마 상태, NOO 배지, VISION 카드.
//! 원본 위쪽 두 줄 자리에 세 줄을 쓴다.

use core::fmt::Write;

use arrayvec::ArrayVec;
use model::{CarrotCruiseState, NooState, Tuna, VisionStatus};
use scene::{Painter, Point, Rect, Rgba};

use crate::layout::{CompactTop, Layout, Row, row};
use crate::tokens::font::weight;
use crate::tokens::{link_status, turn_guide};
use crate::{Look, Ui, round};

pub const GREEN: Rgba = Rgba::hex(0x35D07F);
pub const AMBER: Rgba = Rgba::hex(0xFFBA41);
pub const RED: Rgba = Rgba::hex(0xFF5A5A);
pub const PURPLE: Rgba = Rgba::hex(0xC08CFF);
pub const ORANGE: Rgba = Rgba::hex(0xFF9A1F);
pub const PLAIN: Rgba = Rgba::hex(0xF7F5F2);
const VISION: Rgba = Rgba::hex(0x64DCFF);
/// 모르는 값과 기다리는 상태
const UNKNOWN: Rgba = Rgba::hex(0xB5B0A8);
const DARK: Rgba = Rgba::hex(0x101010);
const SIZE: f32 = 17.0;
const ROWS: [f32; 3] = [25.0, 45.0, 65.0];

pub fn get<'a>(ui: &Ui<'a>) -> Option<&'a Tuna> {
    ui.now.tuna.as_ref().filter(|_| !ui.is_c3())
}

/// 젯슨이 주행 모델을 돌리는 중
pub fn runs(ui: &Ui<'_>) -> bool {
    get(ui).is_some_and(|tuna| !tuna.model.is_empty())
}

pub fn draw_top(
    ui: &Ui<'_>,
    top: &CompactTop,
    compact_vision: bool,
    junction: Option<Rect>,
    p: &mut Painter<'_>,
) {
    let Some(tuna) = get(ui) else { return };
    let start = top.start;
    if runs(ui) {
        let limit = ui.width() - link_status::c4::RIGHT_INSET;
        let size = SIZE * first_fit(ui, tuna, limit - start - 14.0);
        let look = |color| Look::text(size, color);
        let is_warned = !tuna.warning.is_empty();
        let slow = tuna.latency_ms.is_some_and(|ms| ms > 50.0);
        let dot = if is_warned {
            AMBER
        } else if slow {
            RED
        } else {
            GREEN
        };
        p.fill_circle(Point::new(start + 5.0, ROWS[0] - 6.5), 5.0, Rgba::hex(0x000000).alpha(0.6));
        p.fill_circle(Point::new(start + 5.0, ROWS[0] - 6.5), 4.0, dot);
        let mut x = start + 14.0;
        x += ui.text(p, &tuna.model, x, ROWS[0], look(PLAIN)) + 5.0;
        if let Some(temp) = tuna.jetson_temp_c {
            let mut out = Row::new();
            let _ = write!(out, "{}°", round(temp));
            x += ui.text(p, &out, x, ROWS[0], look(if round(temp) > 70 { RED } else { PLAIN })) + 5.0;
        } else if tuna.live {
            x += ui.text(p, "--°", x, ROWS[0], look(UNKNOWN)) + 5.0;
        }
        // 경고는 지연 자리에 적는다. 다 들어가지 않으면 콤마 상태 줄을 내준다.
        let apart = is_warned && x + ui.text_width(&tuna.warning, size, weight::TEXT) > limit;
        if is_warned {
            let (x, y) = if apart { (start, ROWS[1]) } else { (x, ROWS[0]) };
            ui.text(p, &tuna.warning, x, y, look(AMBER).within((limit - x).max(1.0)));
        } else {
            let mut out = Row::new();
            match tuna.latency_ms {
                Some(ms) if ms > 50.0 && ms < 50.05 => out.push_str(">50ms"),
                Some(ms) => _ = write!(out, "{ms:.1}ms"),
                None => out.push_str("--ms"),
            }
            let color = match tuna.latency_ms {
                None => UNKNOWN,
                Some(_) if slow => RED,
                Some(_) => GREEN,
            };
            ui.text(p, &out, x, ROWS[0], look(color));
        }
        if !apart {
            let mut second = Row::new();
            let temp = ui.now.device.and_then(|device| device.cpu_temp_c);
            if let Some(temp) = temp {
                _ = write!(second, "C4 {}°", round(temp));
            } else {
                second.push_str("C4 --°");
            }
            if let Some(load) = tuna.comma_cpu_pct {
                _ = write!(second, " {}%", round(load));
            }
            if let Some(ratio) = ui.now.lateral.steer_ratio {
                _ = write!(second, "  SR {ratio:.1}");
            }
            let hot =
                temp.is_some_and(|t| round(t) > 65) || tuna.comma_cpu_pct.is_some_and(|c| round(c) > 80);
            let look = look(if hot { RED } else { PLAIN }).within((limit - start).max(1.0));
            ui.text(p, &second, start, ROWS[1], look);
        }
    }
    let below = match &top.badge {
        None => 73.0,
        Some(badge) if badge.lines(ui).second.is_some() => 88.0,
        Some(_) => 79.0,
    };
    if let Some(area) = junction {
        draw_junction(ui, area, p);
    }
    draw_third(ui, tuna, (start, below), compact_vision, junction.is_none(), p);
}

/// 첫 줄이 제한속도 표지판에 닿지 않게 줄이는 정도. 경고는 따로 줄을 바꾼다.
fn first_fit(ui: &Ui<'_>, tuna: &Tuna, room: f32) -> f32 {
    if !tuna.warning.is_empty() {
        return 1.0;
    }
    // 값이 바뀌어도 글자 크기가 흔들리지 않게 가장 넓은 숫자로 잰다.
    let temp = if tuna.live || tuna.jetson_temp_c.is_some() { "88°" } else { "" };
    let width = [tuna.model.as_str(), temp, "88.8ms"].map(|text| ui.text_width(text, SIZE, weight::TEXT));
    let gaps = if temp.is_empty() { 5.0 } else { 10.0 };
    ((room - gaps) / width.iter().sum::<f32>()).clamp(0.75, 1.0)
}

/// NOO 배지 · 비전 한 줄 · 분기 · 내비 이름 · 길 이름
fn draw_third(
    ui: &Ui<'_>,
    tuna: &Tuna,
    (start, below): (f32, f32),
    compact_vision: bool,
    show_junction: bool,
    p: &mut Painter<'_>,
) {
    // 원본 두 줄을 그대로 쓸 때는 연산 장치 배지 아래에 놓는다.
    let (y, mut x) = (if runs(ui) { ROWS[2] } else { below }, start);
    if let Some(state) = tuna.noo {
        let w = ui.text_width(state.label(), 15.0, weight::TEXT);
        let rect = Rect::new(x, y - 15.0, w + 12.0, 19.0);
        let (fill, line, ink) = match state {
            NooState::Active => (GREEN, GREEN, DARK),
            NooState::Stock => (DARK.alpha(0.6), PURPLE, PURPLE),
            NooState::Released => (DARK.alpha(0.6), AMBER, AMBER),
            NooState::Waiting => (DARK.alpha(0.6), PLAIN, PLAIN),
            NooState::NoMap => (DARK.alpha(0.6), ORANGE, ORANGE),
        };
        p.fill_rounded(rect, 5.0, fill);
        p.stroke_rounded(rect, 5.0, 1.5, line);
        p.plain_text(ui, state.label(), x + 6.0, y - 0.3, 15.0, ink);
        x += w + 20.0;
    }
    let navigation = &ui.now.navigation;
    let limit = ui.width() - link_status::c4::RIGHT_INSET;
    let mut items = ArrayVec::<(Row, Rgba), 6>::new();
    let mut put = |text: &str, color: Rgba| {
        if !text.is_empty() {
            items.push((row([text]), color));
        }
    };
    if let Some(card) = tuna.vision.as_ref().filter(|_| compact_vision) {
        let [left, right] = card.lanes.map(lane);
        put(
            &row(["VIS ", left, " ", right]),
            if card.status == VisionStatus::Stale { AMBER } else { VISION },
        );
    }
    let source = navigation.source.as_str();
    match ui.now.car.carrot_cruise_state {
        CarrotCruiseState::Active => put("Carrot", GREEN),
        CarrotCruiseState::Cruise => put("CRUISE", GREEN),
        CarrotCruiseState::Waiting => put("Carrot", UNKNOWN),
        CarrotCruiseState::None => {}
    }
    // The second cell is independent of eco. Keep it ahead of the route name.
    let secondary = tuna.second_reason.as_ref().map(|reason| {
        let (label, color) = crate::drive::speed_reason::tuna(ui, reason);
        put(&label, color);
        label
    });
    if show_junction {
        put(&navigation.junction, PURPLE);
    }
    put(source, if source == "vNAVI" { PURPLE } else { ORANGE });
    let main = items.len();
    put_road(&mut items, &navigation.road_name);
    // 길 이름을 뺀 것은 다 보이게 조금 줄이고, 길 이름은 남는 폭만 쓴다.
    let emphasized = |text: &Row| secondary.as_ref() == Some(text);
    let width: f32 = items[..main]
        .iter()
        .map(|(text, _)| {
            ui.text_width(text, SIZE, if emphasized(text) { weight::VALUE } else { weight::TEXT })
        })
        .sum();
    // 회전 안내 중에는 VIS가 이 줄로 올라온다. 하단 바가 있으면 내비 이름까지 맞춘다.
    let gap = if !show_junction && compact_vision { 4.0 } else { 9.0 };
    let gaps = gap * main.saturating_sub(1) as f32;
    let minimum = if show_junction { 0.75 } else { 0.0 };
    let size = SIZE * ((limit - x - gaps) / width.max(1.0)).clamp(minimum, 1.0);
    for (index, (text, color)) in items.iter().enumerate() {
        if (!show_junction && index < main) || limit - x > 24.0 {
            let look = if emphasized(text) { Look::value(size, *color) } else { Look::text(size, *color) };
            x += ui.text(p, text, x, y, look.within(limit - x)) + gap;
        }
    }
}

fn put_road(items: &mut ArrayVec<(Row, Rgba), 6>, name: &str) {
    if !name.is_empty() {
        items.push((row([name]), PLAIN));
    }
}

pub(crate) fn has_turn(ui: &Ui<'_>) -> bool {
    ui.now.navigation.turn.as_ref().is_some_and(|turn| turn.turn_distance > 0.0)
}

/// C4 전용. 다른 안내 문구와 방향을 모르는 안내는 원래 상태줄에 둔다.
fn junction_label(text: &str) -> Option<(Row, Rgba, Rgba)> {
    let (prefix, body, suffix) = if let Some(body) = text.strip_prefix("← ") {
        ("← 좌측 ", body, "")
    } else {
        ("우측 ", text.strip_suffix(" →")?, " →")
    };
    let (fill, border) = match body.split_once(' ')?.0 {
        "분기" => (0x2B124C, PURPLE),
        "합류" => (0x0B2E48, VISION),
        _ => return None,
    };
    Some((row([prefix, body, suffix]), Rgba::hex(fill).alpha(0.92), border))
}

pub(crate) fn junction_area(ui: &Ui<'_>, layout: &Layout) -> Option<Rect> {
    let tuna = get(ui)?;
    junction_label(&ui.now.navigation.junction)?;
    // 정차 유지 문구는 앞차 거리에 따라 아래로 이동한다.
    if crate::road::phase_label::resolve(ui).is_some() {
        return None;
    }
    let speed = &layout.speed;
    let end =
        speed.gap.map_or(speed.mode.right() + 5.0, |gap| gap.rect.right() + crate::tokens::gap_bar::C4.grow);
    let left = 178.0_f32.max(end.ceil() + 4.0);
    let right = if let Some(turn) = ui.now.navigation.turn.as_ref().filter(|turn| turn.turn_distance > 0.0) {
        // 짧은 거리에서는 폭을 고정하고 긴 거리만 실제 회전 안내 너비만큼 비워 둔다.
        let t = turn_guide::C4;
        let distance = ui.distance(turn.turn_distance);
        let width = ui.text_width(&distance, t.distance_size, weight::VALUE).min(t.max_width);
        ui.width() - 146.0_f32.max(turn_guide::c4::TEXT_INSET + width + 8.0)
    } else if tuna.lane.is_some() && lane_area(ui, layout) == Some(CARD) {
        CARD.x - 6.0
    } else {
        ui.width() - 110.0
    };
    // 세 자리 속도의 외곽선 아래에 둔다. 99↔100에서 가로 위치도 그대로다.
    let area = Rect::new(left, 198.0, right - left, 36.0);
    let rim = area.grown(2.0);
    let blocked = area.w < 128.0
        || layout.cards.rects.iter().any(|r| rim.overlaps(r))
        || layout.plot.as_ref().is_some_and(|plot| rim.overlaps(&plot.area));
    (!blocked).then_some(area)
}

fn draw_junction(ui: &Ui<'_>, area: Rect, p: &mut Painter<'_>) {
    let Some((text, fill, border)) = junction_label(&ui.now.navigation.junction) else { return };
    let size = 21.0_f32.min((area.w - 14.0) / ui.text_width(&text, 1.0, weight::VALUE).max(1.0));
    p.fill_rounded(area, 9.0, fill);
    p.stroke_rounded(area, 9.0, 2.5, border);
    let center = area.center();
    ui.text(p, &text, center.x, center.y + size * 0.36, Look::value(size, PLAIN).plain().centered());
}

/// 회전 안내가 없을 때 오른쪽 아래에 놓는 VISION 카드.
pub fn draw_vision(ui: &Ui<'_>, p: &mut Painter<'_>) {
    let Some(card) = get(ui).and_then(|tuna| tuna.vision.as_ref()) else { return };
    if has_turn(ui) {
        return;
    }
    let area = Rect::new(ui.width() - 104.0, 132.0, 92.0, 78.0);
    p.fill_rounded(area, 9.0, DARK.alpha(0.62));
    let x = area.x + 8.0;
    let mut state = row(["VISION "]);
    let color = match (card.status, card.latency_s) {
        (VisionStatus::Running, Some(seconds)) => {
            _ = write!(state, "{seconds:.1}s");
            VISION
        }
        (VisionStatus::Running, None) => (state.push_str("작동"), VISION).1,
        (VisionStatus::Stale, _) => (state.push_str("지연"), AMBER).1,
        (VisionStatus::Waiting, _) => (state.push_str("대기"), UNKNOWN).1,
    };
    let width = area.w - 16.0;
    // 지연 숫자까지 다 보이게 글자를 줄인다.
    let size = 14.0 * (width / ui.text_width(&state, 14.0, weight::TEXT).max(1.0)).clamp(0.7, 1.0);
    ui.text(p, &state, x, area.y + 20.0, Look::text(size, color).plain().within(width + 1.0));
    let [left, right] = card.lanes.map(lane);
    p.plain_text(ui, &row(["L ", left, "   R ", right]), x, area.y + 42.0, 17.0, PLAIN);
    let side = |[left, right]: [bool; 2]| match (left, right) {
        (true, true) => "L+R",
        (true, false) => "L",
        (false, true) => "R",
        (false, false) => "",
    };
    let (sides, word, color) = match (side(card.spots), side(card.clear)) {
        ("", "") => ("", "대기", UNKNOWN),
        ("", clear) => (clear, "미감지", VISION),
        (found, _) => (found, "감지", AMBER),
    };
    let gap = if sides.is_empty() { "" } else { " " };
    let line = row(["BSD ", sides, gap, word]);
    let size = 14.0 * (width / ui.text_width(&line, 14.0, weight::TEXT).max(1.0)).clamp(0.7, 1.0);
    ui.text(p, &line, x, area.y + 65.0, Look::text(size, color).plain().within(width + 1.0));
}

/// 실선 · 점선 · 모름
const fn lane(kind: i32) -> &'static str {
    match kind {
        0 => "┆",
        1 => "|",
        _ => "?",
    }
}

trait PlainText {
    fn plain_text(&mut self, ui: &Ui<'_>, text: &str, x: f32, y: f32, size: f32, color: Rgba);
}

impl PlainText for Painter<'_> {
    fn plain_text(&mut self, ui: &Ui<'_>, text: &str, x: f32, y: f32, size: f32, color: Rgba) {
        ui.text(self, text, x, y, Look::text(size, color).plain());
    }
}
const BADGE: Rect = Rect::new(266.0, 76.0, 136.0, 28.0);
const CARD: Rect = Rect::new(356.0, 138.0, 108.0, 66.0);

fn lane_area(ui: &Ui<'_>, layout: &Layout) -> Option<Rect> {
    let tuna = get(ui)?;
    let mut area = if tuna.vision.is_none() && !has_turn(ui) && layout.plot.is_none() {
        CARD
    } else {
        if layout.cards.is_small() {
            return None;
        }
        BADGE
    };
    if area == BADGE && !runs(ui) {
        let top = layout.compact_top.as_ref()?;
        let below = match &top.badge {
            None => 73.0,
            Some(badge) if badge.lines(ui).second.is_some() => 88.0,
            Some(_) => 79.0,
        };
        area.y = below + 8.0;
    }
    let blocked = layout.cards.rects.iter().any(|r| area.overlaps(r))
        || layout.plot.as_ref().is_some_and(|plot| area.overlaps(&plot.area));
    (!blocked).then_some(area)
}

fn frame(p: &mut Painter<'_>, area: Rect, confirmed: bool, ink: Rgba) {
    p.fill_rounded(area, 6.0, DARK.alpha(0.82));
    if confirmed {
        p.stroke_rounded(area, 6.0, 2.0, ink);
        return;
    }
    // End the dashes on whole pixels on both opposing edges.
    for (length, horizontal) in [(area.w, true), (area.h, false)] {
        let steps = (length / 9.0).round() as i32;
        for i in 0..=steps {
            let at = ((length - 6.0) * i as f32 / steps as f32).round();
            if horizontal {
                for y in [area.y, area.bottom() - 2.0] {
                    p.fill_rect(Rect::new(area.x + at, y, 6.0, 2.0), ink);
                }
            } else {
                for x in [area.x, area.right() - 2.0] {
                    p.fill_rect(Rect::new(x, area.y + at, 2.0, 6.0), ink);
                }
            }
        }
    }
}

fn bars(p: &mut Painter<'_>, track: Rect, lane: model::LanePosition, ink: Rgba) {
    let n = f32::from(lane.count);
    let gap = (track.w / (n * 3.0)).floor().clamp(2.0, 5.0);
    let width = ((track.w - gap * (n - 1.0)) / n).floor().min(14.0);
    let start = track.x + ((track.w - n * width - (n - 1.0) * gap) / 2.0).round();
    for i in 1..=lane.count {
        let x = start + f32::from(i - 1) * (width + gap);
        let active = i == lane.index;
        let h = if active { track.h } else { (track.h * 0.56).round() };
        let color = if active { ink } else { PLAIN.alpha(0.58) };
        p.fill_rounded(Rect::new(x, track.bottom() - h, width, h), 1.0, color);
    }
}

/// Only a fresh, recognized lane may take the otherwise unused VISION slot.
pub fn draw_lane(ui: &Ui<'_>, layout: &Layout, p: &mut Painter<'_>) {
    let Some(lane) = get(ui).and_then(|tuna| tuna.lane) else { return };
    if !(1..=lane.count).contains(&lane.index) {
        return;
    }
    let Some(area) = lane_area(ui, layout) else { return };
    let ink = if lane.confirmed { Rgba::hex(0x30FFDD) } else { Rgba::hex(0xFFBE40) };
    frame(p, area, lane.confirmed, ink);
    let mut number = Row::new();
    let _ = write!(number, "{}/{}", lane.index, lane.count);
    let word = if lane.confirmed { "차로" } else { "추정" };
    let label = |s: &str, size: f32, width: f32| {
        let size = size * (width / ui.text_width(s, size, weight::VALUE).max(1.0)).min(1.0);
        Look::value(size, ink).plain().within(width)
    };
    if lane.count > 10 {
        let text = row([number.as_str(), if lane.confirmed { "" } else { " " }, word]);
        let look = label(&text, 19.0, area.w - 12.0);
        ui.text(p, &text, area.x + area.w / 2.0, area.y + area.h / 2.0 + look.size * 0.36, look.centered());
    } else if area == CARD {
        ui.text(p, &number, area.x + 8.0, area.y + 26.0, label(&number, 23.0, 55.0));
        ui.text(p, word, area.right() - 8.0, area.y + 26.0, label(word, 17.0, 34.0).right());
        bars(p, Rect::new(area.x + 9.0, area.y + 34.0, 90.0, 23.0), lane, ink);
    } else {
        bars(p, Rect::new(area.x + 7.0, area.y + 5.0, 70.0, 18.0), lane, ink);
        let look = label(&number, 20.0, 47.0);
        ui.text(p, &number, area.x + 106.0, area.y + 14.0 + look.size * 0.36, look.centered());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Memory;
    use crate::ui::testing::{fonts, ui};
    use model::{Device, Indicator, LanePosition, PlotSample, TurnGuide, UiSnapshot};

    #[test]
    fn a_lane_moves_clear_of_vision_turns_and_all_eight_plot_modes() {
        let fonts = fonts();
        let mut now = UiSnapshot::default();
        now.drive.started = true;
        for vision in [false, true] {
            for jetson in [false, true] {
                now.tuna = Some(Tuna {
                    model: if jetson { "model".into() } else { String::new() },
                    lane: Some(LanePosition { index: 8, count: 8, confirmed: true }),
                    vision: vision.then(Default::default),
                    ..Tuna::default()
                });
                for turn in [false, true] {
                    now.navigation.turn =
                        turn.then(|| TurnGuide { turn: 2, turn_distance: 230.0, ..TurnGuide::default() });
                    for mode in 0..=8 {
                        now.plot = Some(PlotSample { mode, ..PlotSample::default() });
                        let view = ui(&now, Device::C4, 0.0, &fonts);
                        let layout = Layout::new(&view, &mut Memory::default());
                        let area = lane_area(&view, &layout).unwrap();
                        assert_eq!(layout.plot.is_some(), mode != 0);
                        if !vision && !turn && mode == 0 {
                            assert_eq!(area, CARD);
                        } else if jetson {
                            assert_eq!(area, BADGE);
                        } else {
                            assert!(area.y > BADGE.y && area.right() == BADGE.right());
                        }
                        if let Some(plot) = layout.plot {
                            assert!(!area.overlaps(&plot.area));
                            assert!(plot.curve.w > 0.0 && plot.curve.h > 0.0);
                        }
                    }
                }
            }
        }
        now.navigation.indicator = Some(Indicator { text1: "우 · 준비".into(), ..Indicator::default() });
        let view = ui(&now, Device::C4, 0.0, &fonts);
        let layout = Layout::new(&view, &mut Memory::default());
        assert!(layout.cards.is_small());
        assert_eq!(lane_area(&view, &layout), None);
    }
    #[test]
    fn junction_words_and_colors_follow_the_maneuver() {
        for (kind, fill, border) in [("분기", 0x2B124C, PURPLE), ("합류", 0x0B2E48, VISION)] {
            for distance in ["300m", "120m", "진입"] {
                let body = format!("{kind} {distance}");
                for (input, expected) in [
                    (format!("← {body}"), format!("← 좌측 {body}")),
                    (format!("{body} →"), format!("우측 {body} →")),
                ] {
                    let (label, bg, line) = junction_label(&input).unwrap();
                    assert_eq!(label.as_str(), expected);
                    assert_eq!((bg, line), (Rgba::hex(fill).alpha(0.92), border));
                }
            }
        }
        for other in ["", "분기 100m", "삼성역 분기", "← 진출 100m"] {
            assert!(junction_label(other).is_none());
        }
    }

    #[test]
    fn junction_clears_the_mode_gap_lane_vision_turn_and_plots() {
        use model::DrivingMode::*;
        let fonts = fonts();
        let mut now = UiSnapshot::default();
        now.drive.started = true;
        now.car.gear.push('D');
        now.car.gap = Some(4);
        now.navigation.junction = "분기 300m →".into();
        for mode in [Eco, Safe, Normal, High] {
            now.car.driving_mode = Some(mode);
            for vision in [false, true] {
                now.tuna = Some(Tuna {
                    model: "model".into(),
                    lane: Some(LanePosition { index: 3, count: 3, confirmed: true }),
                    vision: vision.then(Default::default),
                    ..Tuna::default()
                });
                for turn in [false, true] {
                    now.navigation.turn =
                        turn.then(|| TurnGuide { turn_distance: 230.0, turn: 2, ..Default::default() });
                    for plot in 0..=8 {
                        now.plot = Some(PlotSample { mode: plot, ..Default::default() });
                        let view = ui(&now, Device::C4, 0.0, &fonts);
                        let layout = Layout::new(&view, &mut Memory::default());
                        let gap = layout.speed.gap.unwrap().rect.grown(crate::tokens::gap_bar::C4.grow);
                        let lane = lane_area(&view, &layout).unwrap();
                        let right = if turn {
                            let t = turn_guide::C4;
                            let width = view.text_width("230m", t.distance_size, weight::VALUE);
                            (view.width() - turn_guide::c4::TEXT_INSET - width - 8.0).min(330.0)
                        } else if lane == CARD {
                            350.0
                        } else {
                            366.0
                        };
                        let want = Rect::new(178.0, 198.0, right - 178.0, 36.0);
                        assert!(
                            layout.speed.mode.right() + 5.0 < want.x && gap.right() < want.x,
                            "{mode:?} {gap:?}"
                        );
                        let blocked = layout.plot.as_ref().is_some_and(|p| p.area.overlaps(&want.grown(2.0)));
                        assert_eq!(
                            junction_area(&view, &layout),
                            (!blocked).then_some(want),
                            "{mode:?} {gap:?} {plot}"
                        );
                        assert!(!want.overlaps(&lane));
                        assert!(!want.overlaps(&Rect::new(372.0, 132.0, 92.0, 78.0)));
                        if turn {
                            assert!(!want.overlaps(&Rect::new(336.0, 136.0, 180.0, 150.0)));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn junction_stays_below_three_digits_without_moving_at_a_hundred() {
        let fonts = fonts();
        let mut now = UiSnapshot::default();
        now.drive.started = true;
        now.settings.metric = true;
        now.tuna = Some(Tuna::default());
        now.navigation.junction = "분기 300m →".into();
        let mut memory = Memory::default();
        for kph in [99.0, 100.0, 99.0, 108.0, 200.0, 888.0] {
            now.car.speed_kph = kph;
            let view = ui(&now, Device::C4, 0.0, &fonts);
            let layout = Layout::new(&view, &mut memory);
            let bar = junction_area(&view, &layout).unwrap();
            assert_eq!(bar, Rect::new(178.0, 198.0, 188.0, 36.0));
            if layout.speed.slots == 3 {
                assert!(bar.y - 1.25 > layout.speed.speed.y + 3.1);
            }
        }
    }

    #[test]
    fn junction_reserves_long_turn_distances_and_returns_to_the_third_row() {
        use scene::{Item, Scene};
        let fonts = fonts();
        let mut now = UiSnapshot::default();
        now.drive.started = true;
        now.tuna = Some(Tuna { model: "model".into(), ..Default::default() });
        now.navigation.junction = "분기 300m →".into();
        for (metric, meters, text) in [
            (true, 9900.0, "9.9km"),
            (true, 12300.0, "12.3km"),
            (false, 1608.0, "5275ft"),
            (true, 123000.0, "123.0km"),
        ] {
            now.settings.metric = metric;
            now.navigation.turn = Some(TurnGuide { turn: 2, turn_distance: meters, ..Default::default() });
            let view = ui(&now, Device::C4, 0.0, &fonts);
            let layout = Layout::new(&view, &mut Memory::default());
            assert_eq!(view.distance(meters).as_str(), text);
            let t = turn_guide::C4;
            let width = view.text_width(text, t.distance_size, weight::VALUE).min(t.max_width);
            let edge = view.width() - turn_guide::c4::TEXT_INSET - width;
            let area = junction_area(&view, &layout);
            assert_eq!(area.is_some(), edge - 8.0 - 178.0 >= 128.0, "{text}");
            if meters == 123000.0 {
                assert!(area.is_none());
            }
            if let Some(bar) = area {
                assert!(bar.right() <= edge - 7.99 && bar.w >= 128.0);
                continue;
            }
            let mut scene = Scene::default();
            draw_top(&view, layout.compact_top.as_ref().unwrap(), true, None, &mut Painter::new(&mut scene));
            let expected = fonts.shape(&now.navigation.junction, weight::TEXT);
            assert!(
                scene.items.iter().any(|item| {
                    let Item::Text(t) = item else { return false };
                    let glyphs = &scene.glyphs[t.glyphs.start as usize..t.glyphs.end as usize];
                    (glyphs[0].y - ROWS[2]).abs() < 1.0
                        && glyphs.iter().map(|g| g.id).eq(expected.glyphs.iter().map(|g| g.id))
                }),
                "{text}"
            );
        }
    }

    #[test]
    fn junction_yields_to_alerts_signals_and_holds() {
        use model::{Alert, AlertSize, AlertStatus};
        let fonts = fonts();
        let mut now = UiSnapshot::default();
        now.drive.started = true;
        now.tuna = Some(Tuna::default());
        now.navigation.junction = "← 합류 120m".into();
        for alert in [false, true] {
            now.navigation.indicator =
                (!alert).then(|| Indicator { text1: "우 · 준비".into(), ..Default::default() });
            now.drive.alert = alert.then(|| Alert {
                text1: "핸들을 잡으세요".into(),
                size: AlertSize::Mid,
                status: AlertStatus::UserPrompt,
                ..Default::default()
            });
            let mut memory = Memory::default();
            for frame in 0..=10 {
                let view = ui(&now, Device::C4, f64::from(frame) * 0.05, &fonts);
                let mut layout = Layout::new(&view, &mut memory);
                assert!(!layout.cards.rects.is_empty());
                if let Some(area) = junction_area(&view, &layout) {
                    assert!(layout.cards.rects.iter().all(|card| !card.overlaps(&area)));
                }
                layout.cards.rects[0] = Rect::new(200.0, 180.0, 80.0, 30.0);
                assert!(junction_area(&view, &layout).is_none());
            }
        }
        now.drive.alert = None;
        for brake in [false, true] {
            now.car.brake_hold = brake;
            now.car.soft_hold = !brake;
            let view = ui(&now, Device::C4, 0.0, &fonts);
            assert!(junction_area(&view, &Layout::new(&view, &mut Memory::default())).is_none());
        }
    }

    #[test]
    fn a_narrow_bar_keeps_the_full_arrow_and_leaves_the_status_row_alone() {
        use scene::{Item, Scene};
        let fonts = fonts();
        let mut now = UiSnapshot::default();
        now.drive.started = true;
        now.car.carrot_cruise_state = CarrotCruiseState::Active;
        now.tuna = Some(Tuna {
            model: "model".into(),
            noo: Some(NooState::Active),
            vision: Some(model::VisionCard { lanes: [1, 0], ..Default::default() }),
            ..Default::default()
        });
        now.navigation.source = "vNAVI".into();
        now.navigation.junction = "분기 300m →".into();
        now.navigation.turn = Some(TurnGuide { turn: 2, turn_distance: 230.0, ..Default::default() });
        let view = ui(&now, Device::C4, 0.0, &fonts);
        let layout = Layout::new(&view, &mut Memory::default());
        let area = junction_area(&view, &layout).unwrap();
        let mut scene = Scene::default();
        draw_top(
            &view,
            layout.compact_top.as_ref().unwrap(),
            true,
            Some(area),
            &mut Painter::new(&mut scene),
        );
        let texts: Vec<_> = scene
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Text(t) => Some(t),
                _ => None,
            })
            .collect();
        let matches = |t: &scene::TextItem, word: &str| {
            let run = fonts.shape(word, t.weight);
            scene.glyphs[t.glyphs.start as usize..t.glyphs.end as usize]
                .iter()
                .map(|g| g.id)
                .eq(run.glyphs.iter().map(|g| g.id))
        };
        let wide = "우측 분기 300m →";
        let bar = texts.iter().find(|t| matches(t, wide)).unwrap();
        assert_eq!(bar.weight, weight::VALUE);
        assert!(bar.size < 21.0 && view.text_width(wide, bar.size, bar.weight) <= area.w - 14.0 + 0.001);
        let third: Vec<_> = texts
            .iter()
            .filter(|t| (scene.glyphs[t.glyphs.start as usize].y - ROWS[2]).abs() < 1.0)
            .collect();
        assert_eq!(third.len(), 4);
        for (t, word) in third.into_iter().zip(["NOO", "VIS | ┆", "Carrot", "vNAVI"]) {
            assert!(matches(t, word), "{word}");
        }
    }
}
