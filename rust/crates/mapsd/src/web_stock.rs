//! Shared stock display producer. Vector tiles and PNG work run off the model loop.
mod diagnostics;
mod follow;
use super::{monotonic, stock_refresh::Tracking, store_root, Candidate, Source, Turn};
use openpilot_mapsd::{
    display::{RouteFrame, TurnNotice, DEFAULT_VIEW_METERS},
    preview::{self, STOCK_WEB_PATH},
    renderer::{LocationMarker, MapRenderer, Position, SIZE},
    stock_display::{MergeNotice, Motion, Preview, StockDisplay, TurnCandidate},
    stock_route::DisplayRequest,
    tiles::HybridTiles,
};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};

const FRAME_LIFETIME: f64 = 2.;

#[derive(Clone, Copy, PartialEq)]
pub struct Guidance {
    pub candidate: TurnCandidate,
    pub notice: TurnNotice,
    pub last_seen: u64,
    pub connectable: bool,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Target {
    #[default]
    Off,
    Status {
        epoch: u64,
        reason: &'static str,
    },
    Area {
        epoch: u64,
        pose: Position,
        view: f64,
        marker: LocationMarker,
        awaiting_route: bool,
    },
    Hold {
        epoch: u64,
        motion: Motion,
        turn: Option<Guidance>,
        view: f64,
        continuity_lost: bool,
    },
    Active {
        merge: Option<MergeNotice>,
        epoch: u64,
        motion: Motion,
        turn: Option<Guidance>,
        view: f64,
        horizon: f64,
        continuity_lost: bool,
        selection_expired: bool,
    },
}

impl Target {
    fn epoch(self) -> u64 {
        match self {
            Self::Off => 0,
            Self::Status { epoch, .. }
            | Self::Area { epoch, .. }
            | Self::Hold { epoch, .. }
            | Self::Active { epoch, .. } => epoch,
        }
    }

    fn turn(self) -> Option<Guidance> {
        match self {
            Self::Active { turn, .. } | Self::Hold { turn, .. } => turn,
            _ => None,
        }
    }

    pub(super) fn pose(self) -> Option<Position> {
        match self {
            Self::Area { pose, .. } => Some(pose),
            Self::Active { motion, .. } | Self::Hold { motion, .. } => Some(motion.pose),
            _ => None,
        }
    }

    fn key(self) -> (u64, &'static str, Option<(u64, u8, bool, bool)>) {
        let status = match self {
            Self::Area {
                marker: LocationMarker::Last,
                ..
            } => "last",
            Self::Area {
                marker: LocationMarker::Arrow,
                ..
            } => "heading",
            Self::Area { .. } => "location",
            Self::Active {
                selection_expired: true,
                ..
            } => "expired",
            Self::Active { .. } | Self::Hold { .. } => "active",
            _ => self.reason(),
        };
        (
            self.epoch(),
            status,
            self.turn().map(|turn| {
                (
                    turn.candidate.stamp,
                    turn.notice.side,
                    turn.notice.city,
                    turn.connectable,
                )
            }),
        )
    }

    fn continuity_lost(self) -> bool {
        match self {
            Self::Active {
                continuity_lost, ..
            }
            | Self::Hold {
                continuity_lost, ..
            } => continuity_lost,
            _ => false,
        }
    }

    fn selection_expired(self) -> bool {
        matches!(
            self,
            Self::Active {
                selection_expired: true,
                ..
            }
        )
    }

    fn awaiting_route(self) -> bool {
        self.selection_expired()
            || matches!(
                self,
                Self::Area {
                    awaiting_route: true,
                    ..
                }
            )
    }

    fn view(self) -> f64 {
        match self {
            Self::Active { view, .. } | Self::Hold { view, .. } | Self::Area { view, .. } => view,
            _ => DEFAULT_VIEW_METERS,
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::Off => "",
            Self::Status { reason, .. } => reason,
            Self::Hold { .. } | Self::Area { .. } => "position",
            Self::Active { .. } => "route_match",
        }
    }

    fn active(self) -> bool {
        matches!(
            self,
            Self::Hold { .. } | Self::Active { .. } | Self::Area { .. }
        )
    }
}

/// Immutable, display-only copy of *the* selected model path. No reference
/// to the worker or its display matches is ever returned to the model loop.
#[derive(Clone)]
pub(super) struct Verified {
    turn: Turn,
    pose: Position,
    points: Arc<[[f64; 2]]>,
    notice: Option<TurnNotice>,
}

impl Verified {
    pub(super) fn control(tracked: &Tracking, target: Target, now: f64) -> Self {
        let merge = match target {
            Target::Active { epoch, merge, .. } if epoch == tracked.path.turn.epoch => merge,
            _ => None,
        };
        Self {
            turn: tracked.path.turn,
            pose: tracked.motion.pose,
            points: tracked.path.points().into(),
            notice: tracked.path.display_notice(tracked.motion, now, merge),
        }
    }

    pub(super) fn approach(candidate: Candidate, pose: Position, points: &[[f64; 2]]) -> Self {
        Self {
            turn: candidate.turn,
            pose,
            points: points.into(),
            notice: Some(TurnNotice {
                side: candidate.turn.side,
                distance: candidate.distance,
                city: true,
                confirmed: true,
                phase: None,
            }),
        }
    }

    pub(super) fn target(&self, display: Target) -> Target {
        let merge = match display {
            Target::Active { merge, epoch, .. } if epoch == self.turn.epoch => merge,
            _ => None,
        };
        Target::Active {
            epoch: self.turn.epoch,
            motion: Motion {
                pose: self.pose,
                speed: 0.,
            },
            view: display.view(),
            turn: None,
            merge,
            horizon: 0.,
            continuity_lost: false,
            selection_expired: false,
        }
    }
}

fn notice_deadline(started: f64, turn: Option<TurnNotice>, merge: Option<MergeNotice>) -> f64 {
    let at = match (turn.and_then(|t| t.phase), merge) {
        (Some(openpilot_mapsd::display::RampPhase::Merge), Some(evidence)) => {
            (evidence.observed_at as f64 / 1e9).min(started)
        }
        _ => started,
    };
    at + FRAME_LIFETIME
}

#[derive(Default)]
struct Request {
    target: Target,
    verified: Option<Verified>,
    // Badge state is independent of who supplied the display geometry.
    noo_active: bool,
    generation: u64,
    lifetime: u64,
    revision: u64,
    updated: f64,
    remote: (u64, Option<Source>),
    panel: bool,
    web: bool,
    published: Option<(&'static str, f64)>,
    frame: Option<RouteFrame>,
    location: Option<(Position, f64)>,
    // A plain locator can bridge one same-epoch render. If an old
    // heading must be withdrawn, only the client's road layer can stay.
    // Repeated changes cannot extend the original deadline.
    pending_until: Option<f64>,
    png: Vec<u8>,
}

impl Request {
    fn invalidate(&mut self) {
        self.generation += 1;
        self.revision += 1;
        self.published = None;
        self.frame = None;
        self.location = None;
        self.pending_until = None;
        self.png.clear();
    }

    fn retain_snapshot(
        &mut self,
        target: Target,
        owner_changed: bool,
        jumped: bool,
        now: f64,
    ) -> bool {
        if self.target.epoch() != target.epoch()
            || !matches!(
                target,
                Target::Active { .. }
                    | Target::Hold { .. }
                    | Target::Area {
                        marker: LocationMarker::Arrow | LocationMarker::Dot,
                        ..
                    }
            )
            || matches!(
                self.target,
                Target::Area {
                    marker: LocationMarker::Last,
                    ..
                }
            )
            || self.verified.is_some()
            || self.target.awaiting_route()
            || target.awaiting_route()
            || self.target.continuity_lost()
            || target.continuity_lost()
            || self.reason(now) != "ready"
        {
            return false;
        }
        let dot = matches!(
            target,
            Target::Area {
                marker: LocationMarker::Dot,
                ..
            }
        );
        if dot && preview::follow_layers(&self.png).is_none() {
            return false;
        }
        let until = if let Some((_, observed)) = self.location {
            observed + FRAME_LIFETIME
        } else if let Some(expiry) = self.pending_until {
            expiry
        } else if let Some(frame) = self.visible_frame(now) {
            // Keep the entire snapshot for a connectability refinement.
            // A changed turn may reuse only an unannotated road image.
            let same = self.target.turn().zip(target.turn()).is_some_and(|(a, b)| {
                a.candidate.stamp == b.candidate.stamp
                    && a.notice.side == b.notice.side
                    && a.notice.city == b.notice.city
            });
            if !owner_changed
                && !jumped
                && same
                && matches!(self.target, Target::Active { .. })
                && matches!(target, Target::Active { .. })
            {
                self.generation += 1;
                return true;
            }
            if !dot && (!frame.points.is_empty() || frame.turn.is_some_and(|n| n.phase.is_some())) {
                return false;
            }
            frame.valid_until
        } else {
            return false;
        };
        // Keep the pixels, withdraw the previous notice and reject work
        // already in flight. The next accepted raster replaces both at once.
        // A dot means the course was lost. Only a client's cached road
        // layer may bridge the gap, never the old arrow or route pixels.
        let pixels = if dot {
            Vec::new()
        } else {
            std::mem::take(&mut self.png)
        };
        self.invalidate();
        self.png = pixels;
        self.pending_until = Some(until.min(now + 0.5));
        true
    }

    #[cfg(test)]
    fn set_target(&mut self, target: Target, panel: bool, web: bool, now: f64) {
        self.set_input(target, None, false, panel, web, now);
    }

    fn set_input(
        &mut self,
        target: Target,
        verified: Option<Verified>,
        noo_active: bool,
        panel: bool,
        web: bool,
        now: f64,
    ) {
        let owner = self.verified.as_ref().map(|v| v.turn);
        let next = verified.as_ref().map(|v| v.turn);
        let changed_owner = owner != next;
        let web = web && target != Target::Off;
        // A stationary position can extend a route, never old ramp evidence.
        let expired_phase = matches!(target, Target::Hold { .. })
            && self
                .frame
                .as_ref()
                .is_some_and(|f| f.turn.is_some_and(|t| t.phase.is_some()) && now >= f.valid_until);
        let jumped = self
            .target
            .turn()
            .zip(target.turn())
            .is_some_and(|(old, new)| (old.notice.distance - new.notice.distance).abs() > 25.);
        // A brief position dropout invalidates the PNG, but keep the
        // same-epoch passed-turn and deviation guards for recovery.
        if changed_owner
            || self.target.epoch() != target.epoch()
            || (self.target.selection_expired() && !target.selection_expired())
            || (target.selection_expired() && !matches!(self.target, Target::Active { .. }))
            || (self.target.reason() != target.reason()
                && matches!(
                    target,
                    Target::Off
                        | Target::Status {
                            reason: "route" | "route_recalculating",
                            ..
                        }
                ))
        {
            self.lifetime += 1;
        }
        if changed_owner
            || expired_phase
            || self.target.key() != target.key()
            || self.target.awaiting_route() != target.awaiting_route()
            || self.target.continuity_lost() != target.continuity_lost()
            || jumped
        {
            if !self.retain_snapshot(target, changed_owner, jumped, now) {
                self.invalidate();
            }
        } else if matches!(self.target, Target::Hold { .. })
            != matches!(target, Target::Hold { .. })
        {
            // Keep the last frame at a stop, but reject work from before it.
            self.generation += 1;
            if self.pending_until.take().is_some() {
                self.png.clear();
            }
            if matches!(target, Target::Hold { .. }) {
                if let Some((still, _, _)) = preview::follow_layers(&self.png) {
                    self.png.truncate(still.len());
                    self.published = None;
                }
            }
        }
        if matches!(target, Target::Hold { .. })
            && self.target.turn().zip(target.turn()).is_some_and(|(a, b)| {
                (a.notice.distance / 10.).ceil() != (b.notice.distance / 10.).ceil()
            })
        {
            // A stopped car only needs updated metadata, not new pixels.
            self.published = None;
        }
        if self.web != web || self.noo_active != noo_active {
            self.published = None;
        }
        self.noo_active = noo_active;
        self.verified = verified;
        self.target = target;
        self.panel = panel;
        self.web = web;
        self.updated = now;
    }

    fn set_source(&mut self, source: Option<Source>) {
        self.invalidate();
        self.remote = (self.remote.0 + 1, source);
        self.lifetime += 1;
    }

    fn accepts(&self, generation: u64, started: f64, now: f64) -> bool {
        self.generation == generation
            && matches!(self.target, Target::Active { .. })
            && now - self.updated < 1.
            && now - started < 0.5
    }

    fn replace_frame(&mut self, frame: RouteFrame, png: Vec<u8>) {
        self.pending_until = None;
        self.frame = Some(frame);
        self.png = png;
    }

    fn set_location(
        &mut self,
        generation: u64,
        started: f64,
        now: f64,
        pose: Position,
        png: Vec<u8>,
    ) -> bool {
        if !self.web
            || (png.is_empty() && self.reason(now) == "ready")
            || self.generation != generation
            || now - self.updated >= 1.
            || now - started >= 0.5
            || !matches!(self.target, Target::Area { pose: current, marker, .. }
                if marker == LocationMarker::Arrow || current == pose)
        {
            return false;
        }
        self.pending_until = None;
        self.location = Some((pose, now));
        self.png = png;
        true
    }

    fn visible_frame(&self, now: f64) -> Option<&RouteFrame> {
        self.frame.as_ref().filter(|frame| {
            now < frame.valid_until
                || (matches!(self.target, Target::Hold { .. })
                    && frame.turn.is_none_or(|t| t.phase.is_none()))
        })
    }

    fn held_notice(&self, now: f64) -> Option<TurnNotice> {
        let latest = self.target.turn().map(|turn| turn.notice);
        let Some(frame) = self.visible_frame(now) else {
            return latest;
        };
        match (frame.turn, latest) {
            (Some(old), Some(current))
                if old.phase.is_none() && frame.status != "route_position" =>
            {
                Some(TurnNotice {
                    confirmed: old.confirmed,
                    ..current
                })
            }
            _ => frame.turn,
        }
    }

    fn frame_for(&self, now: f64) -> RouteFrame {
        if let Some(model) = &self.verified {
            let merge = match self.target {
                Target::Active { merge, .. } => merge,
                _ => None,
            };
            return RouteFrame {
                camera: Some([
                    model.pose.longitude,
                    model.pose.latitude,
                    model.pose.bearing,
                ]),
                epoch: model.turn.epoch,
                revision: self.revision,
                observed_at: self.updated,
                valid_until: notice_deadline(self.updated, model.notice, merge),
                view_meters: self.target.view(),
                status: "ready".into(),
                turn: model.notice,
                points: model.points.to_vec(),
            };
        }
        let mut frame = self
            .visible_frame(now)
            .cloned()
            .unwrap_or_else(|| RouteFrame {
                camera: None,
                epoch: self.target.epoch(),
                revision: self.revision,
                observed_at: self.updated,
                valid_until: now + FRAME_LIFETIME,
                view_meters: self.target.view(),
                status: self.target.reason().into(),
                turn: self.target.turn().map(|turn| turn.notice),
                points: Vec::new(),
            });
        frame.camera = self
            .target
            .pose()
            .map(|p| [p.longitude, p.latitude, p.bearing]);
        if let Target::Area { marker, .. } = self.target {
            frame.status = if marker == LocationMarker::Last {
                "last_fix"
            } else {
                "location"
            }
            .into();
            frame.valid_until = now + 1.;
        }
        if self.target.awaiting_route() {
            frame.status = "route_wait".into();
            frame.turn = None;
        }
        if matches!(self.target, Target::Hold { .. }) {
            if frame.turn.is_none_or(|notice| notice.phase.is_none()) {
                frame.valid_until = now + FRAME_LIFETIME;
            }
            frame.turn = self.held_notice(now);
        }
        frame
    }

    fn reason(&self, now: f64) -> &'static str {
        if !self.web {
            return "";
        }
        if self.pending_until.is_some_and(|until| now < until) {
            return if self.png.is_empty() {
                "tiles"
            } else {
                "ready"
            };
        }
        if matches!(self.target, Target::Area { .. }) {
            return match self.location {
                Some((_, at)) if now - at < FRAME_LIFETIME && !self.png.is_empty() => "ready",
                Some(_) => "tiles",
                None => "position",
            };
        }
        match self.visible_frame(now).map(|frame| frame.status.as_str()) {
            Some("route_position") => "route_position",
            Some(_) if !self.png.is_empty() => "ready",
            Some("tiles") => "tiles",
            _ if self.verified.is_some() => "tiles",
            _ => self.target.reason(),
        }
    }

    fn guidance(&self, now: f64) -> openpilot_mapsd::display::MapGuidance {
        // Pair the header with the accepted raster, including on a repeated
        // publication. A newer model sample may still be rendering.
        let frame = self.visible_frame(now);
        let current;
        let (status, notice) = match frame {
            Some(f)
                if matches!(self.target, Target::Active { .. })
                    && !self.target.awaiting_route() =>
            {
                (f.status.as_str(), f.turn)
            }
            _ => {
                current = self.frame_for(now);
                (current.status.as_str(), current.turn)
            }
        };
        openpilot_mapsd::display::MapGuidance::new(status, notice, self.noo_active)
    }

    fn publish(&mut self, now: f64, changed: bool) {
        self.publish_at(Path::new(STOCK_WEB_PATH), now, changed);
    }

    fn publish_at(&mut self, path: &Path, now: f64, changed: bool) {
        let reason = self.reason(now);
        if !changed
            && self
                .published
                .is_some_and(|(old, at)| old == reason && (reason.is_empty() || now - at < 1.))
        {
            return;
        }
        let result = if reason.is_empty() {
            match std::fs::remove_file(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            }
        } else {
            let png = if reason == "ready" {
                &self.png[..]
            } else {
                &[]
            };
            // Pending pixels belong to the previous locator. Do not attach
            // a turn or a badge until its own raster has been accepted.
            let guidance =
                (reason == "ready" && self.pending_until.is_none()).then(|| self.guidance(now));
            preview::write_stock_web(path, reason, png, guidance.as_ref())
        };
        match result {
            Ok(()) => self.published = Some((reason, now)),
            Err(error) => eprintln!("mapsd: write stock web preview: {error}"),
        }
    }
}

#[derive(Default)]
pub struct WebStock {
    shared: Arc<Mutex<Request>>,
    running: bool,
    retry_at: f64,
}

impl WebStock {
    pub fn update(
        &mut self,
        (target, verified, noo_active): (Target, Option<Verified>, bool),
        panel: bool,
        web: bool,
        now: f64,
        source: impl FnOnce() -> Option<Source>,
        stop: &Arc<AtomicBool>,
    ) {
        if let Ok(mut request) = self.shared.lock() {
            request.set_input(target, verified, noo_active, panel, web, now);
            request.publish(now, false);
        }
        if target.active() && (panel || web) && !self.running && now >= self.retry_at {
            let worker = Arc::downgrade(&self.shared);
            let stop = Arc::clone(stop);
            if let Ok(mut request) = self.shared.lock() {
                request.set_source(source());
            }
            match std::thread::Builder::new()
                .name("mapsd-stock-display".into())
                .spawn(move || run(&worker, &stop))
            {
                Ok(_) => self.running = true,
                Err(error) => {
                    eprintln!("mapsd: start stock display: {error}");
                    self.retry_at = now + 5.;
                }
            }
        }
    }

    pub fn set_source(&self, source: impl FnOnce() -> Option<Source>) {
        if self.running {
            if let Ok(mut request) = self.shared.lock() {
                request.set_source(source());
            }
        }
    }

    pub fn panel_frame(&self, now: f64) -> Option<RouteFrame> {
        let request = self.shared.lock().ok()?;
        if !request.panel || matches!(request.target, Target::Off) {
            return None;
        }
        Some(request.frame_for(now))
    }
}

fn run(shared: &Weak<Mutex<Request>>, stop: &AtomicBool) {
    let mut diagnostics = diagnostics::TurnLog::default();
    let mut logger = openpilot_logging::producer::Factory::for_runtime()
        .ok()
        .map(|factory| factory.logger());
    let mut remote_revision = None;
    let mut current_lifetime = None;
    let mut tiles = None;
    let mut renderer = MapRenderer::default();
    let mut display = StockDisplay::default();
    let mut backdrop = None;
    while !stop.load(Ordering::Relaxed) {
        let started = monotonic();
        let (target, verified, generation, lifetime, source, web, cached, hold, held_notice) = {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let Ok(mut request) = shared.lock() else {
                return;
            };
            let demanded = (request.panel || request.web) && started - request.updated < 1.;
            let target = if demanded {
                request.target
            } else {
                Target::Off
            };
            let source = if target.active() && remote_revision != Some(request.remote.0) {
                remote_revision = Some(request.remote.0);
                Some(request.remote.1.take())
            } else {
                None
            };
            let hold = match target {
                Target::Hold { motion, .. }
                    if request.web
                        && (request.png.is_empty()
                            || request.pending_until.is_some()
                            || motion.speed >= 0.1) =>
                {
                    Some(request.frame_for(started))
                }
                _ => None,
            };
            // Refresh an unchanged locator once a second. Missing tiles,
            // a new position or a new heading get the full worker cadence.
            let cached = matches!(target, Target::Area { pose, .. }
                if !request.png.is_empty() && request.location.is_some_and(|(old, at)|
                    old == pose && started - at < 1.));
            (
                target,
                request.verified.clone(),
                request.generation,
                request.lifetime,
                source,
                request.web,
                cached,
                hold,
                matches!(target, Target::Hold { .. })
                    .then(|| request.held_notice(started))
                    .flatten(),
            )
        };
        if !matches!(target, Target::Active { .. }) {
            diagnostics.observe(started, target, held_notice, "hold", None, logger.as_mut());
        }
        if current_lifetime != Some(lifetime) {
            current_lifetime = Some(lifetime);
            display = StockDisplay::default();
            backdrop = None;
        }
        if !web
            || !matches!(
                target,
                Target::Active { .. }
                    | Target::Hold { .. }
                    | Target::Area {
                        marker: LocationMarker::Arrow,
                        ..
                    }
            )
        {
            backdrop = None;
        }
        if let Some(source) = source {
            renderer = MapRenderer::default();
            tiles = HybridTiles::new_web(&store_root(), source, Box::new(monotonic))
                .map_err(|error| eprintln!("mapsd: open stock display tile cache: {error}"))
                .ok();
        }

        if let Some(tiles) = tiles.as_mut() {
            tiles.begin_display_frame();
        }
        if let Target::Active {
            merge,
            epoch,
            motion,
            turn,
            view,
            horizon,
            continuity_lost,
            selection_expired,
        } = target
        {
            let mut next_display = display.clone();
            let candidate = turn.map(|turn| turn.candidate);
            let query = DisplayRequest {
                horizon,
                turn: candidate.map(|turn| turn.exit),
                connectable: turn.is_some_and(|turn| turn.connectable),
                stop_at_junction: continuity_lost,
            };
            next_display.set_merge(merge);
            let match_path = |pose, query| {
                let tiles = tiles.as_mut().ok_or_else(|| {
                    openpilot_mapsd::Error::Remote("stock display cache unavailable".into())
                })?;
                renderer.stock_guidance_match(tiles, pose, query)
            };
            let (status, points) = if let Some(model) = &verified {
                ("ready", model.points.to_vec())
            } else if selection_expired {
                let points = next_display.expired_approach(epoch, started, motion, match_path);
                (
                    if points.is_empty() {
                        "location"
                    } else {
                        "ready"
                    },
                    points,
                )
            } else {
                let result = next_display.update_guidance_with_match(
                    epoch,
                    started,
                    motion,
                    candidate,
                    turn.map_or(0, |turn| turn.last_seen),
                    query,
                    match_path,
                );
                match result {
                    Ok(Preview::Path(points)) => ("ready", points.to_vec()),
                    Ok(Preview::Deviated) => ("route_position", Vec::new()),
                    Ok(Preview::NoMatch) => ("route_match", Vec::new()),
                    Err(_) => ("tiles", Vec::new()),
                }
            };
            let turn = turn
                .filter(|turn| status != "route_position" && next_display.show_turn(turn.candidate))
                .map(|turn| TurnNotice {
                    confirmed: next_display.connected(),
                    ..turn.notice
                });
            let turn = if let Some(model) = &verified {
                model.notice
            } else if status == "ready" {
                next_display.ramp_notice().or(turn)
            } else {
                turn
            };
            let valid_until = notice_deadline(started, turn, merge);
            let png = if web && status != "route_position" {
                draw(&mut renderer, tiles.as_mut(), motion, view, &points)
            } else {
                Vec::new()
            };
            let png = if !png.is_empty() {
                follow::pack(
                    &mut backdrop,
                    &mut renderer,
                    motion.pose,
                    view,
                    &points,
                    next_display.match_failure().map(|f| f.reason()),
                    lifetime,
                    started,
                    valid_until,
                    png,
                )
            } else {
                png
            };
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let Ok(mut request) = shared.lock() else {
                return;
            };
            let now = monotonic();
            // Do not evict a fresh raster on a transient tile miss.
            // Deviation must still withdraw it immediately.
            let retry = web
                && png.is_empty()
                && status != "route_position"
                && request.reason(now) == "ready";
            if !retry && request.accepts(generation, started, now) && now < valid_until {
                display = next_display;
                request.revision += 1;
                let frame = RouteFrame {
                    camera: None,
                    epoch,
                    revision: request.revision,
                    observed_at: started,
                    valid_until,
                    view_meters: view,
                    status: status.into(),
                    turn,
                    points,
                };
                request.replace_frame(frame, png);
                if request.web {
                    request.publish(now, true);
                }
                // Only diagnose accepted frames, and never log under the display lock.
                drop(request);
                diagnostics.observe(
                    now,
                    target,
                    turn,
                    status,
                    display.match_failure(),
                    logger.as_mut(),
                );
            }
        } else if let Target::Area {
            pose, view, marker, ..
        } = target
        {
            if web && !cached {
                let png = location(&mut renderer, tiles.as_mut(), pose, view, marker);
                let png = if marker == LocationMarker::Arrow && !png.is_empty() {
                    follow::pack(
                        &mut backdrop,
                        &mut renderer,
                        pose,
                        view,
                        &[],
                        None,
                        lifetime,
                        started,
                        started + FRAME_LIFETIME,
                        png,
                    )
                } else {
                    png
                };
                if let Some(shared) = shared.upgrade() {
                    if let Ok(mut request) = shared.lock() {
                        let now = monotonic();
                        if request.set_location(generation, started, now, pose, png) {
                            request.publish(now, true);
                        }
                    }
                }
            }
        } else if let (Target::Hold { motion, .. }, Some(frame)) = (target, hold) {
            let png = draw(
                &mut renderer,
                tiles.as_mut(),
                motion,
                frame.view_meters,
                &frame.points,
            );
            if let Some(shared) = shared.upgrade() {
                if let Ok(mut request) = shared.lock() {
                    let now = monotonic();
                    if request.web
                        && request.generation == generation
                        && matches!(request.target, Target::Hold { .. })
                        && now - request.updated < 1.
                        && now < frame.valid_until
                        && !png.is_empty()
                    {
                        // A redraw never extends the observation time of a merge.
                        request.replace_frame(frame, png);
                        request.publish(now, true);
                    }
                }
            }
        } else if matches!(
            target,
            Target::Off
                | Target::Status {
                    reason: "route" | "route_recalculating",
                    ..
                }
        ) {
            display = StockDisplay::default();
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn location(
    renderer: &mut MapRenderer,
    tiles: Option<&mut HybridTiles<Source>>,
    pose: Position,
    view: f64,
    marker: LocationMarker,
) -> Vec<u8> {
    let Some(image) = tiles.and_then(|tiles| {
        renderer
            .render_location(tiles, pose, view, marker)
            .ok()
            .flatten()
    }) else {
        return Vec::new();
    };
    preview::encode_gray(&image, SIZE as u32, SIZE as u32).unwrap_or_default()
}

fn draw(
    renderer: &mut MapRenderer,
    tiles: Option<&mut HybridTiles<Source>>,
    motion: Motion,
    view: f64,
    points: &[[f64; 2]],
) -> Vec<u8> {
    if points.is_empty() {
        return location(renderer, tiles, motion.pose, view, LocationMarker::Arrow);
    }
    let Some(map) = tiles
        .and_then(|tiles| {
            renderer
                .render_guidance(tiles, motion.pose, points, view)
                .ok()
        })
        .filter(|map| map.valid_display())
    else {
        return Vec::new();
    };
    preview::encode_gray(&map.image, SIZE as u32, SIZE as u32).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_mapsd::{renderer::Position, stock_route::Exit};

    #[test]
    fn expired_selection_and_recalculation_discard_inflight_turn_and_preserve_heading() {
        let mut request = Request::default();
        let pose = Position {
            latitude: 37.,
            longitude: 127.,
            bearing: 95.,
        };
        let active = |epoch| Target::Active {
            epoch,
            merge: None,
            turn: None,
            view: 300.,
            motion: Motion { pose, speed: 10. },
            horizon: 500.,
            continuity_lost: false,
            selection_expired: false,
        };
        request.set_target(active(5), true, true, 1.);
        let old = request.generation;
        let mut frame = request.frame_for(1.);
        frame.turn = Some(TurnNotice {
            side: 1,
            distance: 100.,
            city: true,
            confirmed: true,
            phase: None,
        });
        frame.points = vec![[127., 37.], [127., 37.001]];
        request.frame = Some(frame);
        request.png = vec![1, 2, 3];
        let locator = |awaiting_route| Target::Area {
            epoch: 0,
            pose,
            view: 300.,
            marker: LocationMarker::Arrow,
            awaiting_route,
        };
        request.set_target(locator(true), true, true, 1.05);
        let waiting = request.frame_for(1.05);
        assert_eq!(waiting.status, "route_wait");
        assert_eq!(waiting.camera.unwrap()[2], 95.);
        assert!(waiting.turn.is_none() && waiting.points.is_empty() && request.png.is_empty());
        assert!(!request.accepts(old, 1., 1.1));
        let before = request.generation;
        request.set_target(locator(false), true, true, 1.1);
        assert!(!request.set_location(before, 1.05, 1.1, pose, vec![1]));
        assert_eq!(request.frame_for(1.1).status, "location");
        request.set_target(
            Target::Status {
                epoch: 0,
                reason: "route_recalculating",
            },
            true,
            true,
            1.2,
        );
        assert_eq!(request.reason(1.2), "route_recalculating");
        request.set_target(active(6), true, true, 1.25);
        assert!(!request.accepts(old, 1., 1.3));
        assert!(request.accepts(request.generation, 1.25, 1.3));
        assert!(request.frame_for(1.3).turn.is_none());
    }

    #[test]
    fn losing_course_or_position_discards_the_previous_locator() {
        let mut request = Request::default();
        let area = |marker| Target::Area {
            awaiting_route: false,
            epoch: 7,
            pose: Position {
                latitude: 37.,
                longitude: 127.,
                bearing: 0.,
            },
            view: 300.,
            marker,
        };
        request.set_target(area(LocationMarker::Arrow), false, true, 1.);
        let Target::Area { pose, .. } = request.target else {
            unreachable!()
        };
        let lifetime = request.lifetime;
        for (now, marker) in [(1., LocationMarker::Dot), (1.1, LocationMarker::Last)] {
            let old = request.generation;
            assert!(request.set_location(old, now, now, pose, vec![1]));
            assert_eq!(request.reason(now), "ready");
            request.set_target(area(marker), false, true, now + 0.1);
            assert_eq!(request.lifetime, lifetime);
            assert!(!request.set_location(old, now, now + 0.1, pose, vec![1]));
            assert!(request.generation > old && request.png.is_empty() && request.frame.is_none());
            assert_eq!(request.reason(now + 0.1), "position");
        }
        let frame = request.frame_for(1.2);
        assert!(frame.points.is_empty() && frame.turn.is_none());
        assert_eq!(frame.status, "last_fix");
        assert_eq!(frame.camera, Some([pose.longitude, pose.latitude, 0.]));
        assert!(request.set_location(request.generation, 1.2, 1.2, pose, vec![2]));
        assert_eq!(request.reason(1.2), "ready");
        assert_eq!(request.reason(3.3), "tiles");
        request.set_target(Target::Off, false, true, 1.3);
        assert!(request.png.is_empty() && request.frame.is_none());
        assert_eq!(request.reason(1.3), "");
    }

    #[test]
    fn a_live_fix_without_course_can_buffer_only_roads_until_its_dot_arrives() {
        let mut r = Request::default();
        let pose = Position {
            latitude: 37.,
            longitude: 127.,
            bearing: 0.,
        };
        let area = |marker| Target::Area {
            epoch: 1,
            pose,
            view: 300.,
            marker,
            awaiting_route: false,
        };
        r.set_target(area(LocationMarker::Arrow), false, true, 1.);
        let mut layers = b"pngbg{}".to_vec();
        layers.extend_from_slice(&3_u32.to_le_bytes());
        layers.extend_from_slice(&2_u32.to_le_bytes());
        layers.extend_from_slice(b"FOL1");
        assert!(r.set_location(r.generation, 1., 1., pose, layers.clone()));
        r.set_target(area(LocationMarker::Dot), false, true, 1.1);
        assert!(r.png.is_empty() && r.frame.is_none());
        assert_eq!(r.reason(1.1), "tiles");
        assert_eq!(r.reason(1.61), "position");
        assert!(r.set_location(r.generation, 1.7, 1.7, pose, vec![1]));
        r.set_target(area(LocationMarker::Arrow), false, true, 1.8);
        assert_eq!(r.reason(1.8), "ready");
        assert_eq!(r.png, [1]);
        r.set_target(
            Target::Status {
                epoch: 1,
                reason: "position",
            },
            false,
            true,
            1.9,
        );
        assert!(r.png.is_empty());
        assert_eq!(r.reason(1.9), "position");
        r.set_target(area(LocationMarker::Arrow), false, true, 2.);
        assert!(r.set_location(r.generation, 2., 2., pose, layers));
        r.set_target(area(LocationMarker::Dot), false, true, 3.9);
        assert_eq!(r.pending_until, Some(4.));
        assert_eq!(r.reason(3.99), "tiles");
        assert_eq!(r.reason(4.), "position");
    }

    #[test]
    fn new_turn_epoch_and_position_loss_invalidate_inflight_output() {
        let mut request = Request::default();
        let motion = Motion {
            pose: Position {
                latitude: 37.,
                longitude: 127.,
                bearing: 90.,
            },
            speed: 15.,
        };
        let turn = Guidance {
            candidate: TurnCandidate {
                exit: Exit::display(2, 777., true).unwrap(),
                stamp: 1,
            },
            notice: TurnNotice {
                side: 2,
                phase: None,
                distance: 777.,
                city: true,
                confirmed: false,
            },
            last_seen: 1,
            connectable: false,
        };
        let active = |epoch, turn| Target::Active {
            merge: None,
            epoch,
            motion,
            turn,
            view: 600.,
            horizon: 1_000.,
            continuity_lost: false,
            selection_expired: false,
        };
        request.set_target(active(1, None), true, true, 1.);
        let generation = request.generation;
        request.png = vec![1];
        request.set_target(active(1, Some(turn)), true, true, 1.1);
        assert!(request.png.is_empty());
        assert!(!request.accepts(generation, 1., 1.1));
        let generation = request.generation;
        request.set_target(active(2, Some(turn)), true, true, 1.2);
        assert!(!request.accepts(generation, 1.1, 1.2));
        let generation = request.generation;
        request.set_target(
            Target::Status {
                epoch: 2,
                reason: "position",
            },
            true,
            true,
            1.3,
        );
        assert!(!request.accepts(generation, 1.2, 1.3));
        assert_eq!(request.reason(1.3), "position");
    }
    fn left_turn(awaiting_route: bool) -> (Target, Verified) {
        let pose = Position {
            longitude: 127.,
            latitude: 37.,
            bearing: 15.,
        };
        let target = Target::Area {
            epoch: 1,
            pose,
            view: 300.,
            marker: LocationMarker::Arrow,
            awaiting_route,
        };
        let points = [[127., 37.], [127., 37.001]];
        let candidate = Candidate {
            turn: Turn {
                epoch: 1,
                stamp: 2,
                side: 1,
                city: true,
            },
            distance: 170.,
        };
        (target, Verified::approach(candidate, pose, &points))
    }

    #[test]
    fn verified_model_overrides_wait_and_never_uses_display_matching() {
        let mut r = Request::default();
        let (target, model) = left_turn(true);
        let points = model.points.to_vec();
        r.set_target(target, true, true, 1.);
        let old = r.generation;
        r.set_input(model.target(target), Some(model), true, true, true, 1.1);
        assert!(!r.accepts(old, 1., 1.1));
        let frame = r.frame_for(1.1);
        assert_eq!(frame.points, points);
        assert_eq!(frame.status, "ready");
        assert!(frame.turn.unwrap().confirmed);
        assert_ne!(r.reason(1.1), "route_match");
        r.frame = Some(frame);
        r.png = vec![1];
        assert!(r.guidance(1.1).noo);
        assert_eq!(r.guidance(1.1).direction.as_deref(), Some("left"));
        let generation = r.generation;
        r.set_target(target, true, true, 1.2);
        assert!(r.png.is_empty());
        assert!(!r.accepts(generation, 1.1, 1.2));
        assert!(!r.guidance(1.2).noo);
        assert_eq!(r.frame_for(1.2).status, "route_wait");
    }

    #[test]
    fn a_verified_turn_survives_a_hidden_or_expired_noo_badge() {
        let (area, model) = left_turn(false);
        let target = model.target(area);
        let mut r = Request::default();
        let path = std::env::temp_dir().join(format!("web-badge-{}", std::process::id()));
        r.set_input(target, Some(model.clone()), false, false, true, 1.);
        r.replace_frame(r.frame_for(1.), vec![1, 2, 3]);
        // Non-navigation model, live NOO, then NoMap. A badge-only change
        // must republish immediately even within the one-second cache.
        for (now, active) in [(1., false), (1.1, true), (1.2, false)] {
            r.set_input(target, Some(model.clone()), active, false, true, now);
            r.publish_at(&path, now, false);
            let bytes = std::fs::read(&path).unwrap();
            let (png, info) =
                preview::stock_guidance(bytes.strip_prefix(b"ready\n").unwrap()).unwrap();
            assert_eq!(png, [1, 2, 3]);
            assert_eq!(r.frame_for(now).points, model.points.as_ref());
            assert_eq!(info.direction.as_deref(), Some("left"));
            assert_eq!(info.distance_m, Some(170.));
            assert!(info.confirmed);
            assert_eq!(info.noo, active);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn pending_locator_pixels_never_carry_the_next_turn() {
        let (area, model) = left_turn(false);
        let mut r = Request::default();
        let path = std::env::temp_dir().join(format!("web-raster-{}", std::process::id()));
        r.set_target(area, false, true, 1.);
        let old = r.generation;
        assert!(r.set_location(old, 1., 1., model.pose, b"locator".to_vec()));
        r.publish_at(&path, 1., true);
        r.set_input(model.target(area), Some(model), true, false, true, 1.1);
        assert!(r.pending_until.is_some());
        assert!(!r.accepts(old, 1., 1.1));
        r.publish_at(&path, 1.1, false);
        let pending = std::fs::read(&path).unwrap();
        assert_eq!(pending, b"ready\nlocator");
        assert!(preview::stock_guidance(&pending).is_none());
        assert!(r.accepts(r.generation, 1.1, 1.2));
        r.replace_frame(r.frame_for(1.1), b"route".to_vec());
        r.publish_at(&path, 1.2, true);
        let accepted = std::fs::read(&path).unwrap();
        let (png, info) =
            preview::stock_guidance(accepted.strip_prefix(b"ready\n").unwrap()).unwrap();
        assert_eq!(png, b"route");
        assert!(info.noo && info.confirmed);
        assert_eq!(info.direction.as_deref(), Some("left"));
        assert_eq!(info.distance_m, Some(170.));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_connectability_update_keeps_only_a_fresh_snapshot_and_rejects_old_work() {
        let mut r = Request::default();
        let motion = Motion {
            pose: Position {
                longitude: 127.,
                latitude: 37.,
                bearing: 15.,
            },
            speed: 8.,
        };
        let active = |epoch, connectable| Target::Active {
            epoch,
            motion,
            view: 300.,
            horizon: 1000.,
            merge: None,
            continuity_lost: false,
            selection_expired: false,
            turn: Some(Guidance {
                candidate: TurnCandidate {
                    exit: Exit::display(2, 162., true).unwrap(),
                    stamp: 5,
                },
                notice: TurnNotice {
                    side: 2,
                    distance: 162.,
                    city: true,
                    confirmed: false,
                    phase: None,
                },
                last_seen: 6,
                connectable,
            }),
        };
        r.set_target(active(1, false), true, true, 1.);
        let mut frame = r.frame_for(1.);
        frame.status = "ready".into();
        r.frame = Some(frame);
        r.png = vec![1];
        let old = r.generation;
        r.set_target(active(1, true), true, true, 1.1);
        assert_eq!(r.reason(1.1), "ready");
        assert_eq!(r.png, [1]);
        assert!(!r.accepts(old, 1., 1.1));
        r.set_target(active(2, true), true, true, 1.2);
        assert!(r.png.is_empty() && r.frame.is_none());
    }

    #[test]
    fn an_unlabelled_locator_survives_one_render_but_cannot_extend_its_lease() {
        let mut r = Request::default();
        let pose = Position {
            longitude: 127.,
            latitude: 37.,
            bearing: 90.,
        };
        let target = Target::Area {
            epoch: 1,
            pose,
            view: 300.,
            marker: LocationMarker::Dot,
            awaiting_route: false,
        };
        r.set_target(target, true, true, 1.);
        assert!(r.set_location(r.generation, 1., 1., pose, vec![1]));
        assert!(!r.set_location(r.generation, 1., 1.05, pose, vec![]));
        assert_eq!(r.png, [1]);
        let active = Target::Active {
            epoch: 1,
            motion: Motion { pose, speed: 10. },
            view: 300.,
            horizon: 1000.,
            turn: None,
            merge: None,
            continuity_lost: false,
            selection_expired: false,
        };
        r.set_target(active, true, true, 2.8);
        assert_eq!(r.reason(2.9), "ready");
        assert_eq!(r.reason(3.), "route_match");
        r.set_target(
            Target::Status {
                epoch: 1,
                reason: "route_recalculating",
            },
            true,
            true,
            3.,
        );
        assert!(r.png.is_empty());
    }

    #[test]
    fn hold_with_changed_guidance_has_only_the_new_notice() {
        let mut request = Request::default();
        let hold = |side| Target::Hold {
            epoch: 1,
            motion: Motion {
                pose: Position {
                    latitude: 37.,
                    longitude: 127.,
                    bearing: 90.,
                },
                speed: 0.,
            },
            turn: Some(Guidance {
                candidate: TurnCandidate {
                    exit: Exit::display(side, 100., true).unwrap(),
                    stamp: side as u64,
                },
                notice: TurnNotice {
                    phase: None,
                    side,
                    distance: 100.,
                    city: true,
                    confirmed: false,
                },
                last_seen: side as u64,
                connectable: false,
            }),
            view: 300.,
            continuity_lost: false,
        };
        let Target::Hold {
            epoch,
            motion,
            turn,
            view,
            continuity_lost,
        } = hold(1)
        else {
            unreachable!()
        };
        request.set_target(
            Target::Active {
                merge: None,
                epoch,
                motion,
                turn,
                view,
                horizon: 1_000.,
                continuity_lost,
                selection_expired: false,
            },
            true,
            true,
            1.,
        );
        let active_generation = request.generation;
        let mut previous = request.frame_for(1.);
        previous.points = vec![[0., 0.], [0., 1.]];
        request.frame = Some(previous);
        request.png = vec![1];
        request.set_target(hold(1), true, true, 1.1);
        assert_ne!(request.generation, active_generation);
        assert_eq!(request.frame_for(1.1).points.len(), 2);
        assert_eq!(request.png, [1]);
        let mut updated = hold(1);
        if let Target::Hold { turn: Some(t), .. } = &mut updated {
            t.notice.distance = 89.;
        }
        request.set_target(updated, true, true, 1.2);
        assert!(request.published.is_none());
        assert_eq!(request.png, [1]);
        assert_eq!(request.reason(1.2), "ready");
        assert_eq!(request.frame_for(1.2).turn.unwrap().distance, 89.);
        let mut phase = request.frame_for(1.2);
        phase.turn.as_mut().unwrap().phase = Some(openpilot_mapsd::display::RampPhase::Merge);
        phase.valid_until = 1.5;
        request.frame = Some(phase);
        assert_eq!(request.frame_for(1.3).valid_until, 1.5);
        request.set_target(updated, true, true, 1.5);
        assert!(request.frame.is_none());
        request.set_target(hold(2), true, true, 2.);
        let current = request.frame_for(2.);
        assert!(current.points.is_empty());
        assert_eq!(current.turn.unwrap().side, 2);
        assert!(request.png.is_empty());
    }
}
