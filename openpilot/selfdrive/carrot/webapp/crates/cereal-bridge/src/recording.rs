//! Match the pictures loggerd wrote to the corresponding camera clock.
//! The catalog's end mtime minus 60 seconds is only an estimate, especially on the last segment.
use crate::log_capnp::event::{Reader, Which};
use capnp::{message::ReaderOptions, serialize::try_read_message};
use carrot_protocol::dashcam::BlackboxCamera;
use std::io::{BufReader, Read};

const SECOND: u64 = 1_000_000_000;
const VALID_WALL: std::ops::Range<u64> = 1_577_836_800 * SECOND..4_102_444_800 * SECOND;
const LOG_LIMIT: u64 = 128 * 1024 * 1024;

/// The same initData is repeated across a route and can be hours behind until the first sync.
/// Use the segment's own valid clocks samples. When a later segment is available, also
/// refuse an earlier, apparently valid date contradicted by a later time correction.
pub struct Timeline {
    offset: u64,
    pub frames: Vec<u64>,
}

impl Timeline {
    pub fn agrees_with(&self, other: &Self) -> bool {
        self.offset.abs_diff(other.offset) <= SECOND
    }
}

/// Unix nanoseconds, one per recorded picture. With no camera, only read the clock.
pub fn read(input: impl Read, camera: Option<BlackboxCamera>) -> Option<Timeline> {
    let mut log = BufReader::new(input.take(LOG_LIMIT));
    let options = ReaderOptions {
        traversal_limit_in_words: Some(1024 * 1024),
        nesting_limit: 16,
    };
    let mut clock: Option<u64> = None;
    let mut last_sample = 0;
    let mut frames = Vec::new();
    while let Some(message) = try_read_message(&mut log, options).ok()? {
        let event = message.get_root::<Reader>().ok()?;
        let mono = event.get_log_mono_time();
        let index = match (camera, event.which().ok()?) {
            (_, Which::Clocks(data)) if event.get_valid() && mono != 0 => {
                let wall = data.ok()?.get_wall_time_nanos();
                let offset = wall.checked_sub(mono)?;
                if !VALID_WALL.contains(&wall)
                    || (camera.is_some()
                        && clock.is_some_and(|old| old.abs_diff(offset) > SECOND / 4))
                {
                    return None;
                }
                // For a later segment used solely as a reference, keep its final
                // synchronized clock even if that segment spans a clock correction.
                last_sample = mono;
                clock = Some(offset);
                continue;
            }
            (Some(BlackboxCamera::Fcamera), Which::RoadEncodeIdx(idx))
            | (Some(BlackboxCamera::Ecamera), Which::WideRoadEncodeIdx(idx)) => idx.ok()?,
            _ => continue,
        };
        let sof = index.get_timestamp_sof();
        if !event.get_valid()
            || sof == 0
            || frames.len() >= 1500
            || frames.last().is_some_and(|&prev| sof <= prev)
        {
            return None;
        }
        frames.push(sof);
    }
    if log.into_inner().limit() == 0
        || (camera.is_some() && frames.last()? - frames.first()? > 75 * SECOND)
    {
        return None;
    }
    let offset = clock?;
    for time in &mut frames {
        if time.abs_diff(last_sample) > 75 * SECOND {
            return None;
        }
        *time = time.checked_add(offset)?;
        if !VALID_WALL.contains(time) {
            return None;
        }
    }
    Some(Timeline { offset, frames })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log_capnp::event;
    use BlackboxCamera::*;
    use capnp::{message::Builder, serialize::write_message};

    fn frame_times(log: &[u8], camera: BlackboxCamera) -> Option<Vec<u64>> {
        Some(read(log, Some(camera))?.frames)
    }

    const BASE: u64 = 1_798_589_723 * SECOND;
    fn add(log: &mut Vec<u8>, mono: u64, fill: impl FnOnce(event::Builder<'_>)) {
        let mut msg = Builder::new_default();
        let mut event = msg.init_root::<event::Builder>();
        event.set_valid(true);
        event.set_log_mono_time(mono);
        fill(event);
        write_message(log, &msg).unwrap();
    }

    #[test]
    fn actual_camera_timestamps_follow_sync_and_skipped_frames() {
        let mut log = Vec::new();
        add(&mut log, SECOND, |e| {
            e.init_init_data().set_wall_time_nanos(BASE)
        });
        add(&mut log, 2 * SECOND, |e| {
            e.init_road_encode_idx().set_timestamp_sof(2 * SECOND - 1)
        });
        add(&mut log, 2 * SECOND, |e| {
            e.init_wide_road_encode_idx().set_timestamp_sof(2 * SECOND)
        });
        add(&mut log, 3 * SECOND, |e| {
            e.init_road_encode_idx().set_timestamp_sof(3 * SECOND)
        });
        assert_eq!(frame_times(&log[..], Ecamera), None);
        add(&mut log, 4 * SECOND, |e| {
            e.init_clocks().set_wall_time_nanos(BASE + 4 * SECOND)
        });
        assert_eq!(
            frame_times(&log[..], Fcamera),
            Some(vec![BASE + 2 * SECOND - 1, BASE + 3 * SECOND])
        );
        assert_eq!(
            frame_times(&log[..], Ecamera),
            Some(vec![BASE + 2 * SECOND])
        );
        add(&mut log, 5 * SECOND, |e| {
            e.init_clocks().set_wall_time_nanos(BASE + 6 * SECOND)
        });
        assert_eq!(frame_times(&log[..], Fcamera), None);
    }

    #[test]
    fn reject_a_plausible_but_stale_clock_before_sync() {
        let clock = |epoch| {
            let mut log = Vec::new();
            add(&mut log, SECOND, |e| {
                e.init_clocks().set_wall_time_nanos(epoch)
            });
            read(&log[..], None)
        };
        let latest = clock(BASE).unwrap();
        assert!(clock(SECOND).is_none());
        assert!(latest.agrees_with(&clock(BASE - 50_000).unwrap()));
        assert!(!latest.agrees_with(&clock(BASE - 31_344 * SECOND).unwrap()));
    }

    #[test]
    fn reject_unrelated_capture_times_and_use_the_final_reference_clock() {
        let mut later = Vec::new();
        add(&mut later, SECOND, |e| {
            e.init_clocks().set_wall_time_nanos(BASE)
        });
        add(&mut later, 2 * SECOND, |e| {
            e.init_clocks().set_wall_time_nanos(BASE + 10 * SECOND)
        });
        assert_eq!(read(&later[..], None).unwrap().offset, BASE + 8 * SECOND);
        let mut unrelated = Vec::new();
        add(&mut unrelated, SECOND, |e| {
            e.init_road_encode_idx().set_timestamp_sof(SECOND)
        });
        add(&mut unrelated, 100 * SECOND, |e| {
            e.init_clocks().set_wall_time_nanos(BASE)
        });
        assert_eq!(frame_times(&unrelated[..], Fcamera), None);
    }

    #[test]
    fn refuses_unsynced_missing_malformed_and_reversed_records() {
        let mut log = Vec::new();
        add(&mut log, SECOND, |e| {
            e.init_init_data().set_wall_time_nanos(SECOND)
        });
        add(&mut log, 2 * SECOND, |e| {
            e.init_road_encode_idx().set_timestamp_sof(2 * SECOND)
        });
        assert_eq!(frame_times(&log[..], Fcamera), None);
        add(&mut log, 3 * SECOND, |e| {
            e.init_clocks().set_wall_time_nanos(BASE)
        });
        assert_eq!(frame_times(&log[..], Ecamera), None);
        assert_eq!(frame_times(&log[..log.len() - 1], Fcamera), None);
        add(&mut log, 4 * SECOND, |e| {
            e.init_road_encode_idx().set_timestamp_sof(SECOND)
        });
        assert_eq!(frame_times(&log[..], Fcamera), None);
    }
}
