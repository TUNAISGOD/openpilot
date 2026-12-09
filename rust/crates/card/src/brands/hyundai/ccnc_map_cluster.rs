//! Render `ccnc_map` 5-slot surrounding vehicles (`FF/LF/RF/LR/RR`) and vehicle
//! class icons (`Car`, `Truck/Bus`, `Person`, `Motorcycle`) onto `CCNC_0x162`.
//!
//! Slots already populated by a stock corner radar are left untouched.
//! On confirmed yellow centerlines (`left_yellow`), `LF` is suppressed so
//! oncoming vehicles across the centerline never appear as adjacent traffic.

use super::{
    wire::{get, set, Values},
    Error,
};
use ccnc_map::{
    cmap::MapOut,
    slots::Slot,
    vision::kind::{KIND_BUS, KIND_CAR, KIND_MOTORCYCLE, KIND_PEDESTRIAN, KIND_TRUCK},
};
use openpilot_control_policy::math::clip;

/// Map `Slot::kind` + highlight state to the `CCNC_0x162` DBC `*_DETECT` code.
///
/// DBC value table for `BO_ 354 CCNC_0x162`:
/// - `3 / 4`: GRAY / WHITE CAR
/// - `5 / 6`: GRAY / WHITE TRUCK (also used for bus)
/// - `7 / 8`: GRAY / WHITE PERSON
/// - `11 / 12`: GRAY / WHITE MOTORCYCLE
#[must_use]
pub fn detect_code(kind: u8, white: bool) -> f64 {
    let base = match kind {
        KIND_TRUCK | KIND_BUS => 5.,
        KIND_PEDESTRIAN => 7.,
        KIND_MOTORCYCLE => 11.,
        KIND_CAR | 0 => 3.,
        _ => 3.,
    };
    base + if white { 1. } else { 0. }
}

fn slot_finite(slot: &Slot) -> bool {
    slot.distance.is_finite() && slot.lateral.is_finite()
}

/// Apply `ccnc_map::cmap::MapOut` onto a `CCNC_0x162` signal map.
///
/// - `FF` (`slots[0]`): updates vehicle class icon when a lead is drawn (and fills `FF`
///   if `front_lead` left it hidden). Keeps white icon while cruise is `enabled`.
/// - `LF` / `RF` (`slots[1..=2]`): fills empty front-side slots with `distance` in
///   `[0.1, 204.5]` m and unsigned `lateral` in `[0.0, 12.7]` m.
/// - `LR` / `RR` (`slots[3..=4]`): fills empty rear/alongside slots with unsigned
///   `distance` in `[0.0, 25.4]` m and unsigned `lateral` in `[0.0, 12.7]` m.
pub fn apply(
    data: &mut Values,
    map: &MapOut,
    enabled: bool,
    left_yellow: bool,
) -> Result<(), Error> {
    if !map.valid {
        return Ok(());
    }

    if let Some(ff) = map.slots[0].filter(slot_finite) {
        let code = detect_code(ff.kind, enabled || ff.detect >= 2);
        let existing = get(data, "FF_DETECT")?;
        if existing != 0. {
            // Preserve stock/front_lead distance & smooth lateral, upgrade icon class.
            data.insert("FF_DETECT".into(), code);
        } else if ff.distance > 0. {
            // Slot::lateral is left-positive; FF_LATERAL is right-positive (-6.4..6.3).
            set(
                data,
                &[
                    ("FF_DETECT", code),
                    ("FF_DISTANCE", clip(f64::from(ff.distance), 0.1, 204.5)),
                    ("FF_LATERAL", clip(-f64::from(ff.lateral), -6.4, 6.3)),
                ],
            );
        }
    }

    let side_specs: [(usize, &str, bool); 4] = [
        (1, "LF", false),
        (2, "RF", false),
        (3, "LR", true),
        (4, "RR", true),
    ];

    for (index, prefix, is_rear) in side_specs {
        if index == 1 && left_yellow {
            continue;
        }
        let Some(slot) = map.slots[index].filter(slot_finite) else {
            continue;
        };
        let detect_field = format!("{prefix}_DETECT");
        if get(data, &detect_field)? != 0. {
            // Do not overwrite an active stock corner-radar slot.
            continue;
        }
        let code = detect_code(slot.kind, slot.detect >= 2);
        let distance = if is_rear {
            clip(f64::from(slot.distance).abs(), 0., 25.4)
        } else {
            clip(f64::from(slot.distance), 0.1, 204.5)
        };
        let lateral = clip(f64::from(slot.lateral).abs(), 0., 12.7);
        data.insert(detect_field.as_str().into(), code);
        data.insert(format!("{prefix}_DETECT_DISTANCE").as_str().into(), distance);
        data.insert(format!("{prefix}_DETECT_LATERAL").as_str().into(), lateral);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_frame() -> Values {
        let mut data = Values::new();
        for (k, v) in [
            ("FF_DETECT", 0.),
            ("FF_DISTANCE", 204.6),
            ("FF_LATERAL", 0.),
        ] {
            data.insert(k.into(), v);
        }
        for prefix in ["LF", "RF", "LR", "RR"] {
            for suffix in ["DETECT", "DETECT_DISTANCE", "DETECT_LATERAL"] {
                data.insert(format!("{prefix}_{suffix}").as_str().into(), 0.);
            }
        }
        data
    }

    fn slot(distance: f32, lateral: f32, detect: u8, kind: u8) -> Slot {
        Slot {
            vid: 1,
            distance,
            lateral,
            detect,
            lane_coord_rel: 0.,
            v_rel: 0.,
            kind,
            kind_confirmed: kind != 0,
            kind_wanted: false,
            vision: 0,
        }
    }

    #[test]
    fn maps_all_five_slots_and_vehicle_class_icons() {
        let mut data = empty_frame();
        data.insert("FF_DETECT".into(), 4.);
        data.insert("FF_DISTANCE".into(), 22.0);
        data.insert("FF_LATERAL".into(), 0.2);
        let map = MapOut {
            radar_log_mono_time: 100,
            generation: 1,
            status: 0,
            ego_lane_coord: 0.,
            lane_width: 3.5,
            slots: [
                Some(slot(22.0, -0.2, 1, KIND_TRUCK)),
                Some(slot(14.5, 3.4, 1, KIND_CAR)),
                Some(slot(18.0, -3.5, 2, KIND_BUS)),
                Some(slot(-6.0, 3.2, 1, KIND_MOTORCYCLE)),
                Some(slot(0.0, -3.3, 2, KIND_PEDESTRIAN)),
            ],
            valid: true,
        };
        apply(&mut data, &map, true, false).unwrap();
        assert_eq!(data["FF_DETECT"], 6.); // White truck (engaged)
        assert_eq!(data["LF_DETECT"], 3.); // Gray car
        assert_eq!(data["LF_DETECT_DISTANCE"], 14.5);
        assert_eq!(data["LF_DETECT_LATERAL"], 3.4);
        assert_eq!(data["RF_DETECT"], 6.); // White truck (bus)
        assert_eq!(data["LR_DETECT"], 11.); // Gray motorcycle
        assert_eq!(data["LR_DETECT_DISTANCE"], 6.0);
        assert_eq!(data["RR_DETECT"], 8.); // White person
        assert_eq!(data["RR_DETECT_DISTANCE"], 0.0);
    }

    #[test]
    fn yellow_centerline_suppresses_lf_and_stock_slot_is_preserved() {
        let mut data = empty_frame();
        data.insert("RF_DETECT".into(), 3.);
        data.insert("RF_DETECT_DISTANCE".into(), 9.0);
        let map = MapOut {
            radar_log_mono_time: 100,
            generation: 1,
            status: 0,
            ego_lane_coord: 0.,
            lane_width: 3.5,
            slots: [
                None,
                Some(slot(15.0, 3.5, 1, KIND_CAR)),
                Some(slot(25.0, -3.5, 1, KIND_TRUCK)),
                None,
                None,
            ],
            valid: true,
        };
        apply(&mut data, &map, false, true).unwrap();
        assert_eq!(data["LF_DETECT"], 0.);
        assert_eq!(data["RF_DETECT"], 3.);
        assert_eq!(data["RF_DETECT_DISTANCE"], 9.0);
    }
}
