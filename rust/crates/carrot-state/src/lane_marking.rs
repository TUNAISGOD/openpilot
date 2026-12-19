//! Latest offboard marking for the two boundaries of the ego lane. Display only.
use openpilot_cereal::log_capnp::event;

pub const SERVICE: &str = "customReservedRawData2";
pub const MAX_AGE_NS: u64 = 500_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paint {
    White,
    Yellow,
    Blue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marking {
    pub paint: Paint,
    pub dashed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayOptions {
    pub ordinary: bool,
    pub blue: bool,
}

impl DisplayOptions {
    #[must_use]
    pub const fn any(self) -> bool {
        self.ordinary || self.blue
    }

    /// A solid yellow left boundary is never drawn: the centerline-candidate option was removed,
    /// and Jetlink's colour head can mislabel white paint at night. Dashed yellow and every white
    /// marking follow the ordinary option.
    #[must_use]
    pub fn allows(self, left: bool, marking: Marking) -> bool {
        match marking.paint {
            Paint::Blue => self.blue,
            Paint::Yellow if left && !marking.dashed => false,
            Paint::White | Paint::Yellow => self.ordinary,
        }
    }
}

impl Marking {
    #[must_use]
    pub fn from_labels(kind: &str, color: &str) -> Option<Self> {
        let paint = match color {
            "white" => Paint::White,
            "yellow" => Paint::Yellow,
            "blue" => Paint::Blue,
            _ => return None,
        };
        let dashed = match kind {
            "dashed" => true,
            "solid" => false,
            _ => return None,
        };
        Some(Self { paint, dashed })
    }

    /// Codes local to the camera renderer, never sent to the vehicle.
    pub const fn camera_code(self) -> i16 {
        let color = match self.paint {
            Paint::White => 10,
            Paint::Yellow => 20,
            Paint::Blue => 30,
        };
        if self.dashed {
            color
        } else {
            color + 1
        }
    }
}

/// A validated `StripNet` display sample. Both sides may be unclassified even
/// when the camera and publisher are current (e.g. lane-change blocking only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StampedFrame {
    pub camera_ns: u64,
    pub markings: [Option<(Marking, u64)>; 2],
}

#[must_use]
pub fn read(event: event::Reader<'_>, now_ns: u64) -> [Option<Marking>; 2] {
    decode(event, now_ns, false).map_or([None; 2], |frame| {
        frame.markings.map(|item| item.map(|(mark, _)| mark))
    })
}

/// For slow consumers. Preserve the oldest contributing observation instead
/// of extending a confirmation by the publisher or polling interval.
#[must_use]
pub fn read_stamped(event: event::Reader<'_>, now_ns: u64) -> [Option<(Marking, u64)>; 2] {
    read_stamped_frame(event, now_ns).map_or([None; 2], |frame| frame.markings)
}

/// As for `read_stamped`, but distinguish an explicit pair of unknowns from
/// a missing, malformed, conflicting or expired observation.
#[must_use]
pub fn read_stamped_frame(event: event::Reader<'_>, now_ns: u64) -> Option<StampedFrame> {
    decode(event, now_ns, true)
}

fn decode(event: event::Reader<'_>, now_ns: u64, strict: bool) -> Option<StampedFrame> {
    if !event.get_valid() {
        return None;
    }
    let event::Which::CustomReservedRawData2(Ok(bytes)) = event.which().ok()? else {
        return None;
    };
    let sent = event.get_log_mono_time();
    let age = now_ns.checked_sub(sent).filter(|age| *age <= MAX_AGE_NS)?;
    if bytes.len() > 8192 {
        return None;
    }
    let packet = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    if packet["type"] != "ccncLaneMarking" || packet["version"] != 1 {
        return None;
    }
    let camera_ns = if strict {
        let camera = packet["cameraMonoTimeNanos"].as_u64()?;
        if sent == 0
            || packet["publishMonoTimeNanos"].as_u64() != Some(sent)
            || packet["mode"] != "stripnet"
            || packet["timing"]["frameMatch"] != "exact"
            || camera == 0
            || camera > sent
            || now_ns - camera > MAX_AGE_NS
        {
            return None;
        }
        camera
    } else {
        sent
    };
    let sides = ["left", "right"];
    let markings = sides.map(|side| {
        let entry = &packet[side];
        let older = entry["typeAgeNs"]
            .as_u64()?
            .max(entry["colorAgeNs"].as_u64()?);
        if older > MAX_AGE_NS - age {
            return None;
        }
        let marking = Marking::from_labels(entry["type"].as_str()?, entry["color"].as_str()?)?;
        if strict && packet["alcBlock"][side] == "yellow" && marking.paint != Paint::Yellow {
            return None;
        }
        let stamp = if strict {
            sent.checked_sub(older)?.min(camera_ns)
        } else {
            sent
        };
        Some((marking, stamp))
    });
    if strict
        && markings == [None; 2]
        && !sides.iter().all(|&side| {
            let entry = &packet[side];
            entry["type"] == "unknown"
                && entry["color"] == "unknown"
                && entry
                    .get("typeAgeNs")
                    .is_some_and(serde_json::Value::is_null)
                && entry
                    .get("colorAgeNs")
                    .is_some_and(serde_json::Value::is_null)
        })
    {
        return None;
    }
    Some(StampedFrame {
        camera_ns,
        markings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn experiments_are_independent() {
        let white = Marking {
            paint: Paint::White,
            dashed: false,
        };
        let yellow = Marking {
            paint: Paint::Yellow,
            dashed: false,
        };
        let yellow_dash = Marking {
            paint: Paint::Yellow,
            dashed: true,
        };
        let blue = Marking {
            paint: Paint::Blue,
            dashed: true,
        };
        let off = DisplayOptions::default();
        assert!(!off.any());
        assert!(!off.allows(true, white));

        let road = DisplayOptions {
            ordinary: true,
            ..off
        };
        assert!(road.allows(true, white));
        assert!(road.allows(true, yellow_dash));
        assert!(road.allows(false, yellow));
        assert!(!road.allows(true, yellow));
        assert!(!road.allows(true, blue));

        // A solid yellow left boundary stays hidden whatever else is on.
        let all = DisplayOptions {
            ordinary: true,
            blue: true,
        };
        assert!(!all.allows(true, yellow));
        assert!(all.allows(false, yellow));
        assert!(all.allows(true, yellow_dash));

        let bus = DisplayOptions { blue: true, ..off };
        assert!(bus.allows(true, blue));
        assert!(bus.allows(false, blue));
        assert!(!bus.allows(true, yellow));
    }

    #[test]
    fn marking_expires_using_both_ages() -> Result<(), capnp::Error> {
        let mut message = capnp::message::Builder::new_default();
        let mut event = message.init_root::<event::Builder<'_>>();
        event.set_log_mono_time(500_000_000);
        event.set_valid(true);
        event.set_custom_reserved_raw_data2(
            br#"{"type":"ccncLaneMarking","version":1,
                "left":{"color":"blue","type":"dashed","typeAgeNs":10,"colorAgeNs":200000000},
                "right":{"color":"unknown","type":"solid","typeAgeNs":10,"colorAgeNs":10}}"#,
        );
        let event = message.get_root_as_reader::<event::Reader<'_>>()?;
        assert_eq!(
            read(event, 800_000_000),
            [
                Some(Marking {
                    paint: Paint::Blue,
                    dashed: true
                }),
                None
            ],
        );
        assert_eq!(read(event, 800_000_001), [None; 2]);
        assert_eq!(read(event, 499_999_999), [None; 2]);
        Ok(())
    }

    #[test]
    fn reuse_skips_conflicting_or_unmatched_sides_and_dates_held_heads() -> Result<(), capnp::Error>
    {
        let mut payload = serde_json::json!({
            "type":"ccncLaneMarking","version":1,"mode":"stripnet","publishMonoTimeNanos":500_000_000,
            "cameraMonoTimeNanos":400_000_000,"timing":{"frameMatch":"exact"},
            "alcBlock":{"right":"yellow"},
            "left":{"type":"dashed","color":"white","typeAgeNs":200_000_000,"colorAgeNs":500},
            "right":{"type":"solid","color":"white","typeAgeNs":99,"colorAgeNs":500}});
        for exact in [true, false] {
            if !exact {
                payload["timing"]["frameMatch"] = "nearest".into();
            }
            let mut m = capnp::message::Builder::new_default();
            let mut event = m.init_root::<event::Builder>();
            event.set_log_mono_time(500_000_000);
            event.set_valid(true);
            event.set_custom_reserved_raw_data2(payload.to_string().as_bytes());
            let e = m.get_root_as_reader::<event::Reader>()?;
            assert_eq!(
                read_stamped(e, 800_000_000).map(|v| v.map(|x| x.1)),
                [exact.then_some(300_000_000), None]
            );
            assert_eq!(read_stamped(e, 800_000_001), [None; 2]);
            assert_eq!(read_stamped(e, 499_999_999), [None; 2]);
        }
        Ok(())
    }
}
