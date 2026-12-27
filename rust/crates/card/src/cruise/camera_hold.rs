use super::{CruiseCarrot, Number};
use openpilot_cereal::custom_capnp::carrot_man;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Default)]
pub(super) enum CameraInput {
    Limit(f64),
    Clear,
    #[default]
    Unavailable,
}

impl CameraInput {
    pub(super) fn from_message(cm: carrot_man::Reader<'_>) -> Self {
        let Some(reason) = cm.get_decel_reason().ok().and_then(|r| r.to_str().ok()) else {
            return Self::Unavailable;
        };
        let speed_type = cm.get_x_spd_type();
        let external_camera = speed_type >= 0 && !matches!(speed_type, 4 | 22 | 100 | 101);
        if reason == "cam" {
            return if external_camera && cm.get_x_spd_dist() >= 0 {
                Self::checked_limit(cm.get_x_spd_limit())
            } else {
                Self::Unavailable
            };
        }
        if reason == "hda" && !cm.get_vehicle_navi_section_active() {
            return if cm.get_vehicle_navi_active() {
                Self::checked_limit(cm.get_vehicle_navi_speed())
            } else {
                Self::Unavailable
            };
        }
        if external_camera && cm.get_active_carrot() == 3 && cm.get_x_spd_dist() > 0 {
            return Self::checked_limit(cm.get_x_spd_limit());
        }
        Self::Clear
    }

    fn checked_limit(limit: i32) -> Self {
        if (30..=200).contains(&limit) {
            Self::Limit(f64::from(limit))
        } else {
            Self::Unavailable
        }
    }
}

// A lost session can invalidate a selection before the cap is applied.
// Do not treat the next report of the same camera as a new selection.
#[derive(Clone, Copy, Default)]
pub(super) enum Restore {
    AwaitingCap,
    Saved {
        selected: Number,
        expires_at: Option<f64>,
    },
    #[default]
    Discarded,
}

#[derive(Default)]
pub(super) enum CameraSpeedHold {
    #[default]
    Off,
    Tracking {
        limit: f64,
        adjusted: bool,
        restore: Restore,
        road: Option<RoadLimit>,
    },
    Holding {
        limit: f64,
        adjusted: bool,
        restore: Restore,
        recovery: Recovery,
    },
}

impl CameraSpeedHold {
    pub(super) fn active(&self) -> bool {
        !matches!(self, Self::Off)
    }

    pub(super) fn update(
        &mut self,
        input: CameraInput,
        mut speed: Number,
        road_limit: Option<RoadLimit>,
        manual: bool,
        keep: bool,
    ) -> Number {
        // A press can precede the button's speed change by several frames.
        if manual {
            self.preserve_selection();
        }
        // Keeping a live selection never writes a higher speed. A changed road
        // or owner invalidates it even if the original context later returns.
        let keep_selection = keep
            && matches!(self, Self::Tracking {
                restore: Restore::AwaitingCap, road: Some(road), ..
            } if Some(*road) == road_limit);
        match input {
            CameraInput::Limit(limit) => {
                let (adjusted, restore) = match self {
                    // A new approach can report the same limit after a gap
                    // in guidance. Only the current selection is eligible.
                    Self::Holding {
                        adjusted: false, ..
                    } if keep => (manual, Restore::AwaitingCap),
                    Self::Tracking {
                        limit: previous,
                        adjusted,
                        restore: pending,
                        ..
                    }
                    | Self::Holding {
                        limit: previous,
                        adjusted,
                        restore: pending,
                        ..
                    } if *previous == limit => {
                        // Keep the selection across handoffs, but restart confirmation.
                        (*adjusted, *pending)
                    }
                    Self::Tracking {
                        limit: previous,
                        adjusted,
                        ..
                    } => {
                        if *previous < limit && !manual && !*adjusted && !keep_selection {
                            speed = speed.min(Number::float(*previous));
                        }
                        (manual, Restore::AwaitingCap)
                    }
                    _ => (manual, Restore::AwaitingCap),
                };
                let road = match self {
                    Self::Tracking { road, .. } => *road,
                    Self::Holding { recovery, .. } => recovery.road_limit,
                    Self::Off => road_limit,
                };
                // The planner applies the approach cap. The selected speed is
                // independent of ego speed, which can be limited by a lead car.
                *self = Self::Tracking {
                    limit,
                    adjusted,
                    restore,
                    road,
                };
            }
            CameraInput::Clear | CameraInput::Unavailable => {
                if let Self::Tracking {
                    limit,
                    adjusted,
                    restore,
                    road,
                } = self
                {
                    if !*adjusted && !keep_selection && speed.value > *limit {
                        if matches!(restore, Restore::AwaitingCap) {
                            *restore = Restore::Saved {
                                selected: speed,
                                expires_at: None,
                            };
                        }
                        speed = Number::float(*limit);
                    }
                    // Missing data can remove the planner's cap before the
                    // camera disappears. Retain its identity across the gap.
                    if matches!(input, CameraInput::Clear) {
                        *self = Self::Holding {
                            limit: *limit,
                            adjusted: *adjusted,
                            restore: *restore,
                            recovery: Recovery {
                                road_limit: *road,
                                ..Default::default()
                            },
                        };
                    }
                }
            }
        }
        speed
    }

    // Check even during handoffs, longitudinal overrides and missing guidance.
    // Revoking a restore must not remove the existing camera cap or rearm a
    // blocked model, lead or road increase.
    pub(super) fn validate_restore(
        &mut self,
        road: Option<RoadLimit>,
        stock_disabled: bool,
        keep_after_camera: bool,
        speed: Number,
        now: f64,
    ) {
        let (restore, baseline, limit) = match self {
            Self::Off => return,
            Self::Tracking {
                restore,
                road,
                limit,
                ..
            } => (restore, *road, *limit),
            Self::Holding {
                restore,
                recovery,
                limit,
                ..
            } => {
                // Only the first confirmed clearance starts the clock. The
                // saved selection carries its deadline through same-limit reports.
                if let Restore::Saved { expires_at, .. } = restore {
                    expires_at.get_or_insert(now + RESTORE_WINDOW);
                }
                (restore, recovery.road_limit, *limit)
            }
        };
        // A safety cap in keep mode is final. Also revoke an old pending
        // restore on enable, including during a transport or control gap.
        if stock_disabled
            || baseline.is_none()
            || ((keep_after_camera || road.is_some()) && road != baseline)
            || matches!(restore, Restore::Saved { expires_at, .. }
                if keep_after_camera || speed.value != limit || expires_at.is_some_and(|end| now >= end))
        {
            *restore = Restore::Discarded;
        }
    }

    // Both a driver adjustment and a completed restore protect the selected
    // speed from a repeat report of this camera. Keep stale requests blocked.
    pub(super) fn preserve_selection(&mut self) {
        match self {
            Self::Tracking {
                adjusted, restore, ..
            }
            | Self::Holding {
                adjusted, restore, ..
            } => {
                *adjusted = true;
                *restore = Restore::Discarded;
            }
            Self::Off => return,
        }
        if let Self::Holding { recovery, .. } = self {
            *recovery = Recovery {
                road_limit: recovery.road_limit,
                ..Default::default()
            };
        }
    }

    pub(super) fn road_speed_applied(&mut self, speed: f64) {
        if let Self::Holding { recovery, .. } = self {
            recovery.model_reference = Some(speed);
            recovery.model = Default::default();
            recovery.lead = Default::default();
        }
    }

    pub(super) fn auto_increases(
        &mut self,
        inputs: SpeedInputs,
        speed: f64,
        model_target: Option<f64>,
        lead_target: f64,
        lead_quiet: bool,
        lead_requested: bool,
    ) -> Increase {
        match self {
            Self::Off => Increase::ALL,
            Self::Tracking { .. } => Increase::default(),
            Self::Holding { recovery, .. } => recovery.increases(
                inputs,
                speed,
                model_target,
                lead_target,
                lead_quiet,
                lead_requested,
            ),
        }
    }
}

impl CruiseCarrot {
    // The planner still controls following distance. Keeping vCruise does
    // not require a lead to be moving at the driver's selected speed.
    pub(super) fn can_keep_camera_speed(
        &self,
        camera: &CameraInput,
        inputs: SpeedInputs,
        distance: f32,
    ) -> bool {
        let selected = self.s.v_cruise_kph.value;
        let road = f64::from(inputs.road_limit);
        let offset = self.s.auto_road_speed_limit_offset;
        inputs.nav.is_some_and(|nav| nav.keep_allowed)
            && road > 0.
            && inputs.speed_up_limit.is_none_or(|limit| limit >= road)
            && (offset < 0 || road + f64::from(offset) >= selected)
            && inputs.motion_clear
            && inputs.radar.is_some()
            && self.s.v_ego_kph_set > 0.
            && self.s._gas_pressed_count < 0
            && !self.s._paddle_decel_active
            && !self.s._steering_interlock_active
            && self.s._soft_hold_active == 0
            && match camera {
                // A direct handoff to another camera retains its planner cap.
                CameraInput::Limit(_) => true,
                CameraInput::Clear => distance == 0. && self.s.desired_speed >= selected,
                CameraInput::Unavailable => false,
            }
    }

    // Run after buttons, pedal sync, automatic reductions and session cancellation.
    // Only the camera's own reduction is reversible.
    pub(super) fn restore_camera_speed(
        &mut self,
        speed: Number,
        inputs: SpeedInputs,
        now: f64,
    ) -> Number {
        if self.pcm_cruise || !self.s.camera_speed_hold.active() {
            return speed;
        }
        let outside_range = self.lead_outside_range();
        let model_limit = if self.s.apply_model_speed < 0. {
            self.model_speed_target(inputs)
                .filter(|_| inputs.model.is_some())
        } else {
            None
        };
        let CameraSpeedHold::Holding {
            adjusted: false,
            restore: Restore::Saved { selected, .. },
            recovery,
            ..
        } = &mut self.s.camera_speed_hold
        else {
            return speed;
        };
        let selected = *selected;

        // A slow lead also counts as "quiet" for rearming lead requests.
        // Here require no lead, or one outside the range and moving fast enough.
        let lead_clear =
            outside_range && (self.s.d_rel == 0. || self.s.v_lead_kph >= selected.value);
        let allowed = lead_clear
            && inputs.lead_steady
            && inputs.motion_clear
            && inputs.nav.is_some_and(|nav| nav.restore_allowed)
            && self.s.desired_speed >= selected.value
            && self.s.v_ego_kph_set > 0.
            && self.s._gas_pressed_count < 0
            && !self.s._pause_auto_speed_up
            && !self.s._paddle_decel_active
            && !self.s._steering_interlock_active
            && self.s._soft_hold_active == 0
            && (self.s.apply_model_speed >= 0. || model_limit.is_some_and(|v| v >= selected.value));

        // The ordinary road window also advances under other speed limits.
        // Start a new window when every restore condition is met. Both source
        // timestamps must reach its end, even if the card loop runs faster.
        let samples = inputs.nav.zip(inputs.radar).filter(|_| allowed);
        let Some((nav, radar)) = samples else {
            recovery.restore_since = None;
            recovery.clear_lead.reset();
            return speed;
        };
        let since = *recovery.restore_since.get_or_insert(now);
        if recovery
            .clear_lead
            .observe(Some(((), radar)), QUIET_SECS, MOTION_MAX_AGE)
            && recovery.road.confirmed(QUIET_SECS)
            && nav.stamp.min(radar) - since >= QUIET_SECS
        {
            self.s.camera_speed_hold.preserve_selection();
            return self.limit_set_speed(selected).min(selected);
        }
        speed
    }
}

// A prolonged stop or blocked road can make the old selection stale.
// Count monotonic seconds since release, including time spent stopped.
const RESTORE_WINDOW: f64 = 30.;

// These windows require successive, fresh source samples. Passage alone never
// rearms a request, and the model/radar may briefly settle as the cap clears.
const QUIET_SECS: f64 = 3.;
const REQUEST_SECS: f64 = 0.3;
pub(super) const NAV_MAX_AGE: f64 = 1.;
pub(super) const MOTION_MAX_AGE: f64 = 0.35;

#[derive(Clone, Copy, Default)]
pub(super) struct SpeedInputs {
    pub(super) nav: Option<NavSample>,
    pub(super) road_limit: i32,
    pub(super) speed_up_limit: Option<f64>,
    pub(super) model: Option<f64>,
    pub(super) radar: Option<f64>,
    pub(super) motion_clear: bool,
    pub(super) lead_steady: bool,
}

impl SpeedInputs {
    pub(super) fn road_sample(self) -> Option<(RoadLimit, f64)> {
        self.nav.map(|nav| {
            (
                RoadLimit {
                    limit: self.road_limit,
                    source: nav.source,
                },
                nav.stamp,
            )
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct RoadLimit {
    limit: i32,
    source: u64,
}

#[derive(Clone, Copy)]
pub(super) struct NavSample {
    stamp: f64,
    source: u64,
    restore_allowed: bool,
    keep_allowed: bool,
}

impl NavSample {
    pub(super) fn from_message(cm: carrot_man::Reader<'_>, stamp: f64) -> Option<Self> {
        let owner = cm.get_navi_owner().ok()?.to_str().ok()?;
        let session = cm.get_navi_session_id().ok()?.to_str().ok()?;
        if !owner.is_empty()
            && (!cm.get_navi_control_allowed() || !(0..=1000).contains(&cm.get_navi_owner_age_ms()))
        {
            return None;
        }
        let mut source = DefaultHasher::new();
        (owner, session).hash(&mut source);
        // CarrotMan selects the lowest target. A turn, ramp or other
        // restriction can be present even when "road" wins that comparison.
        let reason = cm.get_decel_reason().ok()?.to_str().ok()?;
        let clear_path = !cm.get_vehicle_navi_section_active()
            && (0..=2).contains(&cm.get_active_carrot())
            && cm
                .get_atc_type()
                .ok()
                .and_then(|s| s.to_str().ok())
                .is_some_and(|kind| matches!(kind, "" | "none" | "straight"));
        Some(Self {
            stamp,
            source: source.finish(),
            restore_allowed: reason == "road" && clear_path,
            keep_allowed: match reason {
                "cam" | "hda" => !cm.get_vehicle_navi_section_active(),
                "road" | "vturn" | "route" => clear_path && !cm.get_vehicle_navi_active(),
                _ => false,
            },
        })
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Increase {
    pub(super) model: bool,
    pub(super) lead: bool,
    pub(super) road: bool,
    pub(super) confirmed_road_increase: bool,
}

impl Increase {
    pub(super) const ALL: Self = Self {
        model: true,
        lead: true,
        road: true,
        confirmed_road_increase: false,
    };

    pub(super) fn explicit(inputs: SpeedInputs) -> Self {
        Self {
            model: inputs.nav.is_some() && inputs.model.is_some(),
            lead: inputs.nav.is_some() && inputs.radar.is_some(),
            road: inputs.nav.is_some(),
            confirmed_road_increase: false,
        }
    }
}

#[derive(Default)]
pub(super) struct Recovery {
    road_limit: Option<RoadLimit>,
    road: Confirmation<RoadLimit>,
    clear_lead: Confirmation<()>,
    restore_since: Option<f64>,
    model_reference: Option<f64>,
    model: RequestRecovery,
    lead: RequestRecovery,
}

impl Recovery {
    fn increases(
        &mut self,
        inputs: SpeedInputs,
        speed: f64,
        model_target: Option<f64>,
        lead_target: f64,
        lead_quiet: bool,
        lead_requested: bool,
    ) -> Increase {
        let road = inputs.road_sample();
        let same_road = self.road.continues(road, NAV_MAX_AGE);
        let confirmed = self.road.observe(road, QUIET_SECS, NAV_MAX_AGE);
        if !same_road {
            self.model = Default::default();
            self.lead = Default::default();
        }
        let mut road_increase = false;
        if let Some((current, _)) = road.filter(|_| confirmed) {
            // A new owner or session can establish a baseline after it settles.
            road_increase = self.road_limit.is_some_and(|previous| {
                previous.source == current.source
                    && previous.limit > 0
                    && previous.limit < current.limit
            });
            if current.limit > 0
                || self
                    .road_limit
                    .is_none_or(|previous| previous.source != current.source)
            {
                self.road_limit = Some(current);
            }
        }
        // Negative ApplyModelSpeed can lower the set speed along with the
        // target. Compare the old request against the set speed at passage.
        let model_reference = *self.model_reference.get_or_insert(speed);
        let model = self.model.observe(
            inputs.model.filter(|_| road.is_some()).zip(model_target),
            model_target.is_some_and(|target| target <= model_reference),
            model_target.is_some_and(|target| target > speed),
        );
        let lead = self.lead.observe(
            inputs
                .radar
                .filter(|_| road.is_some())
                .map(|stamp| (stamp, lead_target)),
            lead_quiet,
            lead_requested,
        );
        Increase {
            model: confirmed && model,
            lead: confirmed && lead,
            road: road_increase,
            confirmed_road_increase: road_increase,
        }
    }
}

struct Confirmation<T> {
    samples: Option<(T, f64, f64)>,
}

impl<T> Default for Confirmation<T> {
    fn default() -> Self {
        Self { samples: None }
    }
}

impl<T: Copy + PartialEq> Confirmation<T> {
    fn reset(&mut self) {
        self.samples = None;
    }

    fn continues(&self, value: Option<(T, f64)>, max_gap: f64) -> bool {
        self.samples
            .zip(value)
            .is_some_and(|((previous, _, last), (current, stamp))| {
                current == previous && (0. ..max_gap).contains(&(stamp - last))
            })
    }

    fn observe(&mut self, value: Option<(T, f64)>, duration: f64, max_gap: f64) -> bool {
        let Some((value, stamp)) = value else {
            self.reset();
            return false;
        };
        let first = if self.continues(Some((value, stamp)), max_gap) {
            self.samples.map_or(stamp, |(_, first, _)| first)
        } else {
            stamp
        };
        self.samples = Some((value, first, stamp));
        self.confirmed(duration)
    }

    fn confirmed(&self, duration: f64) -> bool {
        self.samples
            .is_some_and(|(_, first, last)| last - first >= duration)
    }
}

#[derive(Default)]
struct RequestRecovery {
    last: Option<f64>,
    phase: RequestPhase,
}

enum RequestPhase {
    WaitingForQuiet(Confirmation<()>),
    WaitingForIncrease {
        quiet_target: f64,
        samples: Confirmation<()>,
    },
    Restored,
}

impl Default for RequestPhase {
    fn default() -> Self {
        Self::WaitingForQuiet(Confirmation::default())
    }
}

impl RequestRecovery {
    fn observe(&mut self, sample: Option<(f64, f64)>, quiet: bool, increasing: bool) -> bool {
        let Some((stamp, target)) = sample else {
            *self = Self::default();
            return false;
        };
        if !self
            .last
            .is_some_and(|last| (0. ..MOTION_MAX_AGE).contains(&(stamp - last)))
        {
            self.phase = Default::default();
        }
        self.last = Some(stamp);
        match &mut self.phase {
            RequestPhase::WaitingForQuiet(samples) => {
                if samples.observe(quiet.then_some(((), stamp)), QUIET_SECS, MOTION_MAX_AGE) {
                    self.phase = RequestPhase::WaitingForIncrease {
                        quiet_target: target,
                        samples: Confirmation::default(),
                    };
                }
                false
            }
            RequestPhase::WaitingForIncrease {
                quiet_target,
                samples,
            } => {
                if quiet {
                    *quiet_target = quiet_target.min(target);
                }
                // Require a change in the request itself. A separate source
                // lowering the set speed cannot revive the previous request.
                let new_request = increasing && target >= *quiet_target + 2.;
                if !samples.observe(
                    new_request.then_some(((), stamp)),
                    REQUEST_SECS,
                    MOTION_MAX_AGE,
                ) {
                    return false;
                }
                self.phase = RequestPhase::Restored;
                true
            }
            RequestPhase::Restored => true,
        }
    }
}

#[cfg(test)]
mod tests;
