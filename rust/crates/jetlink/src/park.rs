//! "Parked" for the App's model pick also means in P with the ignition on.
//!
//! Carrot's daemon applies a model picked on the comma only while parked
//! (`IsOffroad and not IsOnroad`): a link that drops and rejoins on the road
//! must keep the model the App runs. Where the comma takes its power from the
//! car's harness (an HDA connector), turning the ignition off turns the comma
//! off too, so that moment never comes and a pick made in Carrot Web never
//! reaches the App. The car standing in P, stopped, with openpilot not engaged
//! is as safe a moment: during the upload and the App's build the comma drives
//! on its own model, and the App's model joins only by the usual gate.
pub mod r2;

use openpilot_cereal::{car_capnp::car_state, log_capnp::event};
use openpilot_messaging::{runtime::SubMaster, state::Options};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Once,
    },
    thread,
    time::{Duration, Instant},
};

/// The same manager state is used for saving a Jetson choice and applying it.
/// It also works with the ignition off, when carState is not published.
pub fn offroad() -> bool {
    offroad_in(Path::new("/data/params/d"))
}

fn offroad_in(params: &Path) -> bool {
    let read = |name: &str| std::fs::read_to_string(params.join(name));
    read("IsOffroad").is_ok_and(|value| value.trim() == "1")
        && !read("IsOnroad").is_ok_and(|value| value.trim() == "1")
}

/// Older than this, a carState or selfdriveState says nothing.
const FRESH: Duration = Duration::from_millis(500);
/// The watcher wakes every 100 ms, also with no publisher at all.
const WATCHED: Duration = Duration::from_secs(2);

// Maintenance cannot rely on a latched boolean if the subscriber stalls.
static MAINTENANCE: std::sync::Mutex<Maintenance> = std::sync::Mutex::new(Maintenance::NEW);
pub fn maintenance_park_status() -> (bool, &'static str) {
    let reason = MAINTENANCE
        .lock()
        .map_or("park-lock", |seen| seen.strict.reason(Instant::now()));
    (reason == "OK", reason)
}

pub fn maintenance_parked() -> bool {
    maintenance_park_status().0
}

/// The reason [`update_park_status`] gives when it allows an update offroad.
pub const OFFROAD: &str = "offroad";

/// For a Jetson update only: strictly in Park, or offroad with the ignition
/// off or the car disconnected, where no vehicle state is published. Onroad,
/// missing or late vehicle state still refuses.
pub fn update_park_status() -> (bool, &'static str) {
    let offroad = offroad();
    MAINTENANCE.lock().map_or((false, "park-lock"), |seen| {
        seen.update_status(Instant::now(), offroad)
    })
}

struct Maintenance {
    /// Valid messages by their source time. Only these can prove Park.
    strict: Seen,
    /// The last messages of any validity. These can only refuse.
    heard: Seen,
    /// When the watcher last looked. Silence is no evidence without it.
    watched: Option<Instant>,
}

impl Maintenance {
    const NEW: Self = Self {
        strict: Seen::NEW,
        heard: Seen::NEW,
        watched: None,
    };

    fn update_status(&self, now: Instant, offroad: bool) -> (bool, &'static str) {
        let reason = self.strict.reason(now);
        if reason == "OK" || !offroad {
            return (reason == "OK", reason);
        }
        if self
            .watched
            .is_none_or(|at| now.saturating_duration_since(at) >= WATCHED)
        {
            return (false, "park-lock");
        }
        match self.heard.contradiction(now) {
            Some(reason) => (false, reason),
            None => (true, OFFROAD),
        }
    }
}

static IN_PARK: AtomicBool = AtomicBool::new(false);

// !in_park() includes reverse, neutral, stale data and an unstarted watcher.
// Only a fresh, valid Drive sample can start or finish a moving qualification.
static DRIVE_SAMPLE: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

pub(crate) fn in_drive() -> bool {
    DRIVE_SAMPLE
        .lock()
        .is_ok_and(|sample| sample.is_some_and(|at| at.elapsed() < FRESH))
}

/// In P, stopped and not engaged, by carState and selfdriveState received in
/// the last 500 ms. False until [`spawn`] has heard both.
pub fn in_park() -> bool {
    IN_PARK.load(Ordering::Acquire)
}

/// The rule, apart from freshness.
pub fn decide(gear_park: bool, standstill: bool, v_ego: f32, engaged: bool) -> bool {
    gear_park && standstill && v_ego.abs() < 0.01 && !engaged
}

#[derive(Clone, Copy, Default)]
struct Seen {
    car: Option<(Instant, bool, bool, f32)>,
    selfdrive: Option<(Instant, bool)>,
}

impl Seen {
    const NEW: Self = Self {
        car: None,
        selfdrive: None,
    };

    /// What a fresh message says against standing still and disengaged. A
    /// missing or old one says nothing here.
    fn contradiction(&self, now: Instant) -> Option<&'static str> {
        let fresh = |at: Instant| now.saturating_duration_since(at) < FRESH;
        let (_, park, standstill, v_ego) = self
            .car
            .filter(|car| fresh(car.0))
            .unwrap_or((now, true, true, 0.0));
        let engaged = self.selfdrive.is_some_and(|(at, on)| fresh(at) && on);
        let reason = Self {
            car: Some((now, park, standstill, v_ego)),
            selfdrive: Some((now, engaged)),
        }
        .reason(now);
        (reason != "OK").then_some(reason)
    }

    fn reason(&self, now: Instant) -> &'static str {
        let fresh = |at: Instant| now.saturating_duration_since(at) < FRESH;
        let (car_at, park, standstill, v_ego) = match self.car {
            Some(v) => v,
            None => return "carState 없음/무효",
        };
        if !fresh(car_at) {
            return "carState 지연(>=500ms)";
        }
        let (selfdrive_at, engaged) = match self.selfdrive {
            Some(v) => v,
            None => return "selfdriveState 없음/무효",
        };
        if !fresh(selfdrive_at) {
            return "selfdriveState 지연(>=500ms)";
        }
        if decide(park, standstill, v_ego, engaged) {
            "OK"
        } else if !park {
            "P단 아님"
        } else if !standstill {
            "standstill=false"
        } else if engaged {
            "주행 보조 활성"
        } else {
            "|vEgo|>=0.01"
        }
    }

    fn parked(&self, now: Instant) -> bool {
        self.reason(now) == "OK"
    }
}

fn sample_time(now: Instant, mono_ns: u64, stamp: u64) -> Option<Instant> {
    let age = Duration::from_nanos(mono_ns.checked_sub(stamp)?);
    if stamp == 0 || age >= FRESH {
        return None;
    }
    now.checked_sub(age)
}

fn watch() -> Result<(), String> {
    let mut sub = SubMaster::for_runtime(&["carState", "selfdriveState"], Options::default())
        .map_err(|e| e.to_string())?;
    let mut seen = Seen::default();
    let mut strict = Seen::default();
    let mut heard = Seen::default();
    loop {
        sub.update(Duration::from_millis(100))
            .map_err(|e| e.to_string())?;
        let now = Instant::now();
        let clock = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let mono_ns = clock.tv_sec as u64 * 1_000_000_000 + clock.tv_nsec as u64;
        let car = sub.state.topic("carState").map_err(|e| e.to_string())?;
        if car.updated {
            strict.car = None;
            let mut drive = None;
            if let Ok(event) = car.event() {
                if let Ok(event::Which::CarState(Ok(state))) = event.which() {
                    let park = state.get_gear_shifter() == Ok(car_state::GearShifter::Park);
                    heard.car = Some((now, park, state.get_standstill(), state.get_v_ego()));
                    if car.valid {
                        seen.car = heard.car;
                        if state.get_can_valid() && !state.get_can_timeout() {
                            strict.car = sample_time(now, mono_ns, event.get_log_mono_time())
                                .map(|at| (at, park, state.get_standstill(), state.get_v_ego()));
                            if state.get_gear_shifter() == Ok(car_state::GearShifter::Drive) {
                                drive = strict.car.map(|(at, ..)| at);
                            }
                        }
                    }
                }
            }
            if let Ok(mut sample) = DRIVE_SAMPLE.lock() {
                *sample = drive;
            }
        }
        let selfdrive = sub
            .state
            .topic("selfdriveState")
            .map_err(|e| e.to_string())?;
        if selfdrive.updated {
            strict.selfdrive = None;
        }
        if selfdrive.updated {
            if let Ok(event) = selfdrive.event() {
                if let Ok(event::Which::SelfdriveState(Ok(state))) = event.which() {
                    let engaged = state.get_enabled() || state.get_active();
                    heard.selfdrive = Some((now, engaged));
                    if selfdrive.valid {
                        seen.selfdrive = Some((now, state.get_enabled()));
                        strict.selfdrive = sample_time(now, mono_ns, event.get_log_mono_time())
                            .map(|at| (at, engaged));
                    }
                }
            }
        }
        if let Ok(mut v) = MAINTENANCE.lock() {
            *v = Maintenance {
                strict,
                heard,
                watched: Some(now),
            };
        }
        IN_PARK.store(seen.parked(now), Ordering::Release);
    }
}

/// Starts the watcher once for the process. A failure only leaves the pick
/// for the next time the comma is offroad, as before.
pub fn spawn() {
    static START: Once = Once::new();
    START.call_once(|| {
        let started = thread::Builder::new()
            .name("jetlink-park".into())
            .spawn(|| loop {
                if let Err(error) = watch() {
                    if let Ok(mut v) = MAINTENANCE.lock() {
                        *v = Maintenance::NEW;
                    }
                    IN_PARK.store(false, Ordering::Release);
                    if let Ok(mut sample) = DRIVE_SAMPLE.lock() {
                        *sample = None;
                    }
                    eprintln!("jetlink park watcher: {error}");
                }
                thread::sleep(Duration::from_secs(2));
            });
        if let Err(error) = started {
            eprintln!("jetlink park watcher thread: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_p_stopped_and_disengaged_counts() {
        assert!(decide(true, true, 0.0, false));
        assert!(!decide(false, true, 0.0, false), "D or N while stopped");
        assert!(!decide(true, false, 0.0, false), "not at standstill");
        assert!(!decide(true, true, 0.5, false), "still rolling");
        assert!(!decide(true, true, 0.0, true), "engaged");
    }

    #[test]
    fn maintenance_checks_source_age_not_only_receipt() {
        let now = Instant::now();
        for stamp in [0, 500_000_000, 1_000_000_001] {
            assert!(sample_time(now, 1_000_000_000, stamp).is_none());
        }
        assert_eq!(
            sample_time(now, 1_000_000_000, 900_000_000),
            now.checked_sub(Duration::from_millis(100))
        );
    }
    #[test]
    fn both_messages_must_be_fresh() {
        let now = Instant::now();
        let old = now - Duration::from_secs(1);
        let mut seen = Seen::default();
        assert!(!seen.parked(now), "nothing heard yet");
        seen.car = Some((now, true, true, 0.0));
        assert!(!seen.parked(now), "no selfdriveState yet");
        seen.selfdrive = Some((now, false));
        assert!(seen.parked(now));
        seen.selfdrive = Some((old, false));
        assert!(!seen.parked(now), "stale selfdriveState");
        seen.selfdrive = Some((now, false));
        seen.car = Some((old, true, true, 0.0));
        assert!(!seen.parked(now), "stale carState");
    }

    #[test]
    fn silence_offroad_counts_only_while_the_watcher_is_looking() {
        let now = Instant::now();
        let mut state = Maintenance::NEW;
        assert_eq!(state.update_status(now, true), (false, "park-lock"));
        state.watched = Some(now - WATCHED);
        assert_eq!(state.update_status(now, true), (false, "park-lock"));
        state.watched = Some(now - WATCHED / 2);
        assert_eq!(state.update_status(now, true), (true, OFFROAD));
        assert!(!state.update_status(now, false).0);
        // An invalid message cannot prove Park, but it can refuse.
        state.heard.car = Some((now, false, false, 9.0));
        assert_eq!(state.update_status(now, true), (false, "P단 아님"));
        state.heard = Seen::NEW;
        state.heard.selfdrive = Some((now, true));
        assert_eq!(state.update_status(now, true), (false, "주행 보조 활성"));
        state.heard = Seen::NEW;
        state.heard.car = Some((now, true, true, 0.0));
        assert_eq!(state.update_status(now, true), (true, OFFROAD));
        assert!(!state.update_status(now, false).0);
    }

    #[test]
    fn reason_names_each_blocking_signal() {
        let now = Instant::now();
        let old = now - Duration::from_secs(1);
        let mut seen = Seen::default();
        assert_eq!(seen.reason(now), "carState 없음/무효");
        seen.car = Some((old, true, true, 0.0));
        assert_eq!(seen.reason(now), "carState 지연(>=500ms)");
        seen.car = Some((now, true, true, 0.0));
        assert_eq!(seen.reason(now), "selfdriveState 없음/무효");
        seen.selfdrive = Some((old, false));
        assert_eq!(seen.reason(now), "selfdriveState 지연(>=500ms)");
        seen.selfdrive = Some((now, false));
        assert_eq!(seen.reason(now), "OK");
        seen.car = Some((now, false, true, 0.0));
        assert_eq!(seen.reason(now), "P단 아님");
        seen.car = Some((now, true, false, 0.0));
        assert_eq!(seen.reason(now), "standstill=false");
        seen.car = Some((now, true, true, 0.02));
        assert_eq!(seen.reason(now), "|vEgo|>=0.01");
        seen.car = Some((now, true, true, f32::NAN));
        assert_eq!(seen.reason(now), "|vEgo|>=0.01");
        seen.car = Some((now, true, true, 0.0));
        seen.selfdrive = Some((now, true));
        assert_eq!(seen.reason(now), "주행 보조 활성");
    }
}
