//! The shared Grid8 camera graph and NX4's parked model preference.
//! See ajouatom/openpilot 23e807d05, jetlink/parallax_wire.py and parallax/vision/side.py.
use crate::{
    jetson_pick::PARALLAX_SHA, model_spec::ModelSpec, px420_wire::Profile as Grid8, Error,
};
use std::{fs, io::Write, path::Path};

pub(crate) const CAPABILITY: &str = "carrot_parallax_v3104";
pub(crate) const SOURCE: &str = "c335f5e14a242a2ea9f72f8769b19626d6877173";
pub(crate) const NX4_BASE: &str = "84087a5b78118acc40234bfd8ef64235421f1aab";
const DEFAULT_RELEASE: &[u8] = include_bytes!("../data/host_release.json");
const FILE: &str = "parallax-personal-v3104";
pub(crate) use crate::px420_wire::{PREFIX, REPLY};
const SIZE: usize = 80;
const PIXELS: usize = 2 * SIZE * SIZE;
const HEADER: usize = 10;
const SIDE: usize = HEADER + 1;
pub(crate) const MOTION: usize = SIDE + PIXELS / 2 + 16 * 128 + 16;

pub(crate) fn spec() -> Result<ModelSpec, Error> {
    let spec = ModelSpec::parse(include_bytes!("../data/parallax.json"))?;
    if spec.sha256 != PARALLAX_SHA
        || spec.nbytes != 766_236_295
        || !spec.stateful()
        || spec.navigation()
        || spec.output_count()? != 22_040
        || spec.range("action")? != [2062, PREFIX]
    {
        return Err(Error::Contract("Parallax graph pin"));
    }
    Ok(spec)
}

/// A Grid8 pick never changes the LS2 preference, rollback chain or fault markers.
/// Keep the previous filename so older choices can still request recovery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub current: bool,
    pub requested: bool,
    pub local: bool,
    pub failed: bool,
    pub requested_id: Option<&'static str>,
    pub current_id: Option<&'static str>,
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    boot: String,
    current: bool,
    requested: bool,
    #[serde(default)]
    local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grid8: Option<String>,
}

// The external NOO id is unchanged. Persist the versioned policy key for
// both the request and its approval so neither upgrade nor downgrade can
// silently activate a different runtime with the same graph and id.
fn saved_policy(key: &str) -> Option<Grid8> {
    Grid8::ALL.into_iter().find(|p| p.capability() == key)
}

impl Choice {
    fn target(&self) -> Option<Grid8> {
        if self.local && self.requested {
            return self.grid8.as_deref().and_then(saved_policy);
        }
        None
    }

    /// A pick for replaced weights already falls back to LS2. It needs a new
    /// parked choice, but must not block the next Jetson update.
    fn superseded(&self) -> bool {
        self.local
            && self
                .grid8
                .as_deref()
                .is_some_and(|key| crate::px420_wire::SUPERSEDED.contains(&key))
    }
}

fn boot_id() -> std::io::Result<String> {
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let id = boot.trim();
    if id.is_empty() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(id.into())
}

/// The web atomically replaces the file even when explicitly retrying the
/// same model. Bind the budget and HELLO to that particular saved choice.
#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LocalRequest {
    pub(crate) to_px: bool,
    saved: Option<(u64, std::time::SystemTime)>,
}

fn read_choice(cache: &Path) -> std::io::Result<(Option<Choice>, LocalRequest)> {
    use std::{io::Read, os::unix::fs::MetadataExt};
    let mut file = match fs::File::open(cache.join(FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let choice: Choice = serde_json::from_slice(&bytes)?;
    let request = if choice.local {
        let meta = file.metadata()?;
        LocalRequest {
            to_px: choice.target().is_some(),
            saved: Some((meta.ino(), meta.modified()?)),
        }
    } else {
        LocalRequest::default()
    };
    Ok((Some(choice), request))
}

pub(crate) fn local_request(cache: &Path) -> std::io::Result<LocalRequest> {
    read_choice(cache).map(|(_, request)| request)
}

/// Only an explicit Grid8 choice can request an engine. The legacy bool
/// remains readable, but can only cause a return to the base runtime.
pub(crate) fn boot_profile(cache: &Path) -> Profile {
    requested_profile(read_choice(cache).ok().and_then(|(choice, _)| choice))
}

fn requested_profile(choice: Option<Choice>) -> Profile {
    let id = choice.and_then(|choice| choice.target()).map(Grid8::id);
    Profile {
        current: id.is_some(),
        requested: id.is_some(),
        local: id.is_some(),
        failed: false,
        requested_id: id,
        current_id: id,
    }
}

pub fn profile(cache: &Path) -> Profile {
    let (choice, request) = read_choice(cache).unwrap_or_default();
    let mut profile = requested_profile(choice);
    profile.current_id = LocalBoot::read(cache).ok().and_then(|state| {
        profile.failed = profile.requested && state.request == request && state.failed;
        if !state.active {
            return None;
        }
        match state.active_grid8.as_deref() {
            Some(key) => saved_policy(key).map(Grid8::id),
            None => Some(crate::jetson_pick::PARALLAX_ID),
        }
    });
    profile.current = profile.current_id.is_some();
    profile.local = profile.current || profile.requested;
    profile
}

/// A rejected switch can end the USB session. Bound retries across new Clients
/// and daemon restarts without overwriting a concurrent web choice.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct LocalBoot {
    boot: String,
    #[serde(default)]
    request: LocalRequest,
    to_px: u8,
    to_base: u8,
    active: bool,
    #[serde(default)]
    active_grid8: Option<String>,
    #[serde(default)]
    r2_drive_attempted: bool,
    #[serde(default)]
    failed: bool,
}

impl LocalBoot {
    const FILE: &'static str = "nx4-switch-boot";

    fn read(cache: &Path) -> std::io::Result<Self> {
        let boot = boot_id()?;
        match fs::read(cache.join(Self::FILE)) {
            Ok(bytes) => {
                let saved: Self = serde_json::from_slice(&bytes)?;
                if saved.boot == boot {
                    return Ok(saved);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(Self {
            boot,
            ..Self::default()
        })
    }

    fn for_request(cache: &Path, request: LocalRequest) -> std::io::Result<Self> {
        let mut state = Self::read(cache)?;
        if state.request != request {
            state.request = request;
            state.to_px = 0;
            state.to_base = 0;
            state.r2_drive_attempted = false;
            state.failed = false;
        }
        Ok(state)
    }

    pub(crate) fn failed(cache: &Path, request: LocalRequest) -> std::io::Result<bool> {
        Ok(Self::for_request(cache, request)?.failed)
    }

    // Reserve before any work on the peer. A failed attempt waits for Park,
    // even across owner restarts. Never spend the parked selector's budget.
    pub(crate) fn claim_grid8_drive(cache: &Path, request: LocalRequest) -> std::io::Result<bool> {
        let mut state = Self::for_request(cache, request)?;
        if state.active || state.failed || state.r2_drive_attempted || !request.to_px {
            return Ok(false);
        }
        state.r2_drive_attempted = true;
        store_json(cache, Self::FILE, &state)?;
        Ok(true)
    }

    pub(crate) fn r2_warmed(cache: &Path) -> std::io::Result<bool> {
        let state = Self::read(cache)?;
        Ok(state.active
            && state.active_grid8.as_deref() == Some(Grid8::NooV8R2.capability())
            && !state.failed
            && state.request.to_px
            && state.request == local_request(cache)?)
    }

    // Serialize the final identity check and activation with Web selection.
    // A repeated pick for the same id has a new request and needs Park again.
    pub(crate) fn activate_grid8(
        cache: &Path,
        request: LocalRequest,
        policy: Grid8,
    ) -> Result<(), Error> {
        let _guard = choice_lock(cache)?;
        let (saved, current) = read_choice(cache)?;
        if current != request || saved.and_then(|c| c.target()) != Some(policy) {
            return Err(Error::Closed);
        }
        let mut state = Self::for_request(cache, request)?;
        if state.failed {
            return Err(Error::Closed);
        }
        let key = policy.capability();
        state.active = true;
        state.active_grid8 = Some(key.into());
        store_json(cache, Self::FILE, &state)?;
        Ok(())
    }

    pub(crate) fn reject(cache: &Path, request: LocalRequest) -> std::io::Result<()> {
        let mut state = Self::for_request(cache, request)?;
        state.failed = true;
        state.active = false;
        state.active_grid8 = None;
        store_json(cache, Self::FILE, &state)
    }

    pub(crate) fn claim(cache: &Path, request: LocalRequest, base: bool) -> std::io::Result<bool> {
        let mut state = Self::for_request(cache, request)?;
        let attempts = if base {
            &mut state.to_base
        } else {
            &mut state.to_px
        };
        // The first request may only retire a session that already saw frames.
        if *attempts >= 2 {
            return Ok(false);
        }
        *attempts += 1;
        store_json(cache, Self::FILE, &state)?;
        Ok(true)
    }

    pub(crate) fn set_active(cache: &Path, engine: Option<Grid8>) -> std::io::Result<()> {
        let mut state = Self::read(cache)?;
        let id = engine.map(Grid8::capability);
        if state.active != id.is_some() || state.active_grid8.as_deref() != id {
            state.active = id.is_some();
            state.active_grid8 = id.map(str::to_owned);
            store_json(cache, Self::FILE, &state)?;
        }
        Ok(())
    }
}

// Maintenance restarts the host on V8. Give the already approved, live choice
// its normal two attempts to return, even if it used them on this boot. Never
// replace a preference, clear a rejection or grant approval to another choice.
// A base model running as a fallback for another saved one is not ready.
pub(crate) fn return_ready(cache: &Path, id: &str, arm: bool) -> Result<(), Error> {
    use crate::jetson_pick::{base_choice, base_sha};
    let base = base_choice(cache)?;
    let (choice, request) = read_choice(cache)?;
    let mut state = LocalBoot::read(cache)?;
    let target = choice.as_ref().and_then(Choice::target);
    let expected = match target {
        Some(policy) => policy.id(),
        None => base.as_str(),
    };
    if base_sha(&base).is_none()
        || expected != id
        || choice
            .as_ref()
            .is_some_and(|c| c.requested && target.is_none() && !c.superseded())
        || state.active != target.is_some()
        || (state.active
            && (state.active_grid8.as_deref() != target.map(Grid8::capability)
                || (state.request == request && state.failed)))
    {
        return Err(Error::Contract(
            "saved choice differs from the live baseline",
        ));
    }
    if arm && state.request == request && (state.to_px != 0 || state.to_base != 0) {
        state.to_px = 0;
        state.to_base = 0;
        store_json(cache, LocalBoot::FILE, &state)?;
    }
    Ok(())
}

pub fn save(cache: &Path, requested: bool, parked: bool) -> Result<(), Error> {
    if requested {
        return Err(Error::Contract("retired Parallax policy"));
    }
    store(cache, None, parked)
}

pub fn save_grid8(cache: &Path, id: &str, parked: bool) -> Result<(), Error> {
    let grid8 = Grid8::from_id(id).ok_or(Error::Contract("unknown Grid8 model"))?;
    store(cache, Some(grid8), parked)
}

fn store(cache: &Path, target: Option<Grid8>, parked: bool) -> Result<(), Error> {
    if !parked {
        return Err(Error::Contract("orin_park_required"));
    }
    fs::create_dir_all(cache)?;
    let _guard = choice_lock(cache)?;
    write_choice(cache, target)
}

fn choice_lock(cache: &Path) -> std::io::Result<fs::File> {
    let dir = fs::File::open(cache)?;
    dir.lock()?;
    Ok(dir)
}

/// A verified replacement inventory retires only the exact split request
/// sent in HELLO. Serialize with Web picks, preserving the base/LS2 chain.
pub(crate) fn retire_noo(cache: &Path, request: LocalRequest) -> Result<LocalRequest, Error> {
    let _guard = choice_lock(cache)?;
    let (saved, current) = read_choice(cache)?;
    if current != request || saved.and_then(|choice| choice.target()) != Some(Grid8::NooV8) {
        return Err(Error::Closed);
    }
    write_choice(cache, None)?;
    Ok(local_request(cache)?)
}

fn write_choice(cache: &Path, target: Option<Grid8>) -> Result<(), Error> {
    store_json(
        cache,
        FILE,
        &Choice {
            boot: boot_id()?,
            current: false,
            requested: target.is_some(),
            local: true,
            grid8: target.map(|p| p.capability().to_owned()),
        },
    )
    .map_err(Into::into)
}

pub(crate) fn store_json(
    cache: &Path,
    name: &str,
    value: &impl serde::Serialize,
) -> std::io::Result<()> {
    fs::create_dir_all(cache)?;
    let mut file = tempfile::NamedTempFile::new_in(cache)?;
    file.write_all(&serde_json::to_vec(value)?)?;
    file.as_file().sync_all()?;
    file.persist(cache.join(name))
        .map_err(|error| error.error)?;
    fs::File::open(cache)?.sync_all()?;
    Ok(())
}

/// The signed boot gate always starts V8. Grid8 is a parked local extension.
pub(crate) fn device_release() -> &'static [u8] {
    DEFAULT_RELEASE
}

#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub mode: u8,
    pub speed: f32,
    pub curvature: f32,
    pub left: bool,
    pub right: bool,
    pub left_blindspot: bool,
    pub right_blindspot: bool,
    pub frame: u32,
    pub eof: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Action {
    pub mode: u8,
    pub acceleration: f32,
    pub curvature: f32,
    pub should_stop: bool,
}

impl Action {
    /// A missing or ineligible policy answer never changes the base plan.
    pub(crate) fn decode(mode: u8, reply: &[f32]) -> Option<Self> {
        let &[actual, acceleration, curvature, stop] =
            reply.get(PREFIX..crate::px420_wire::ACTION_END)?
        else {
            return None;
        };
        if !(1..=2).contains(&mode)
            || actual != f32::from(mode)
            || !(-3.5..=2.).contains(&acceleration)
            || !(-0.2..=0.2).contains(&curvature)
            || (mode == 1 && curvature != 0.)
            || (stop != 0. && stop != 1.)
        {
            return None;
        }
        Some(Self {
            mode,
            acceleration,
            curvature,
            should_stop: stop == 1.,
        })
    }
}

pub struct Sample {
    motion: Motion,
    pairs: Vec<u16>,
}

impl Sample {
    /// Only the two road-camera strips are sent. The optional audio area and
    /// its mask remain zero, including after a sensor failure.
    pub(crate) fn pack(self, frame: u32, slot: &mut [f32]) -> Option<u8> {
        let m = self.motion;
        if m.frame != frame || m.mode > 2 || slot.len() != MOTION {
            return None;
        }
        slot[..4].copy_from_slice(&[
            f32::from(m.mode),
            m.speed,
            m.curvature,
            f32::from(
                u8::from(m.left)
                    | (u8::from(m.right) << 1)
                    | (u8::from(m.left_blindspot) << 2)
                    | (u8::from(m.right_blindspot) << 3),
            ),
        ]);
        for (dest, value) in slot[4..HEADER].iter_mut().zip([
            m.frame >> 16,
            m.frame,
            (m.eof >> 48) as u32,
            (m.eof >> 32) as u32,
            (m.eof >> 16) as u32,
            m.eof as u32,
        ]) {
            *dest = f32::from(value as u16);
        }
        slot[HEADER] = 1.;
        for (dest, pair) in slot[SIDE..].iter_mut().zip(self.pairs) {
            *dest = f32::from(pair);
        }
        Some(m.mode)
    }
}

#[derive(Clone, Copy, Default)]
struct Corner {
    offset: usize,
    weight: f64,
}

#[derive(Default)]
pub struct SideSampler {
    layout: [usize; 3],
    warp: [f32; 9],
    grid: Vec<[Corner; 4]>,
}

// One lookup combines the 2x2 mean and the camera's limited-to-full luma range.
const HALF_RANGE: [u8; 1021] = {
    let mut lut = [0; 1021];
    let mut sum = 64;
    while sum <= 940 {
        let scaled = (sum - 64) * 255;
        // Match numpy.round, including exact ties at an even integer.
        let rounded = (scaled + 438) / 876;
        lut[sum] = (if scaled % 876 == 438 {
            rounded & !1
        } else {
            rounded
        }) as u8;
        sum += 1;
    }
    while sum <= 1020 {
        lut[sum] = 255;
        sum += 1;
    }
    lut
};

impl SideSampler {
    /// The big model warp already includes live calibration, camera intrinsics
    /// and yaw trim. Compose the two 43-degree rays with its model projection
    /// (the inverse of calibration::warp's big matrix). Cache until it changes.
    fn calibrate(&mut self, layout: [usize; 3], warp: [f32; 9]) -> Option<()> {
        let [width, height, stride] = layout;
        let k = warp.map(f64::from);
        let fl = 40. / 15_f64.to_radians().tan();
        self.grid.clear();
        self.grid.reserve(PIXELS);
        for side in [-43_f64, 43.] {
            let (sin, cos) = side.to_radians().sin_cos();
            for row in 0..SIZE {
                for col in 0..SIZE {
                    let y = (col as f64 - 40.) / fl;
                    let z = (row as f64 - 48.) / fl;
                    let depth = cos - sin * y;
                    let u = 455. * (sin + cos * y) + 256. * depth;
                    let v = 455. * z + 151.8 * depth;
                    let dot = |i: usize| k[i] * u + k[i + 1] * v + k[i + 2] * depth;
                    let denom = 2. * dot(6);
                    if !denom.is_finite() || denom <= 0. {
                        return None;
                    }
                    let (x, y) = (dot(0) / denom, dot(3) / denom);
                    let (x0, y0) = (x.floor(), y.floor());
                    let (fx, fy) = (x - x0, y - y0);
                    self.grid.push(std::array::from_fn(|i| {
                        let (dx, dy) = (i % 2, i / 2);
                        let (a, b) = (x0 + dx as f64, y0 + dy as f64);
                        if a < 0. || b < 0. || a >= (width / 2) as f64 || b >= (height / 2) as f64 {
                            return Corner::default();
                        }
                        Corner {
                            offset: 2 * (b as usize * stride + a as usize),
                            weight: (if dx == 0 { 1. - fx } else { fx })
                                * (if dy == 0 { 1. - fy } else { fy }),
                        }
                    }));
                }
            }
        }
        self.warp = warp;
        self.layout = layout;
        Some(())
    }

    pub fn sample(
        &mut self,
        motion: Motion,
        luma: &[u8],
        layout: [usize; 3],
        warp: [f32; 9],
    ) -> Option<Sample> {
        let [width, height, stride] = layout;
        if width < 2
            || height < 2
            || width % 2 != 0
            || height % 2 != 0
            || width > stride
            || stride.checked_mul(height)? > luma.len()
            || !warp.iter().all(|v| v.is_finite())
            || motion.mode > 2
            || !motion.speed.is_finite()
            || motion.speed < 0.
            || !motion.curvature.is_finite()
            || motion.eof == 0
        {
            return None;
        }
        if self.layout != layout || self.warp != warp || self.grid.len() != PIXELS {
            self.calibrate(layout, warp)?;
        }
        let pixel = |corners: &[Corner; 4]| {
            let mut value = 0.5;
            for &Corner { offset: i, weight } in corners {
                let sum = usize::from(luma[i])
                    + usize::from(luma[i + 1])
                    + usize::from(luma[i + stride])
                    + usize::from(luma[i + stride + 1]);
                value += f64::from(HALF_RANGE[sum]) * weight;
            }
            value as u8
        };
        let pairs = self
            .grid
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([pixel(&p[0]), pixel(&p[1])]))
            .collect();
        Some(Sample { motion, pairs })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{adapter::Adapter, contract, jetson_pick, wire::Version, Deadline};
    use sha2::{Digest, Sha256};

    fn motion() -> Motion {
        Motion {
            mode: 2,
            frame: 0x1234_abcd,
            eof: 0x0001_2345_6789_abcd,
            speed: 17.5,
            curvature: 0.0002,
            left: false,
            right: true,
            left_blindspot: false,
            right_blindspot: false,
        }
    }

    #[test]
    fn grid8_connects_only_to_pinned_px421_host_and_original_noo420() {
        for (policy, data, sha) in [
            (
                Grid8::Px421,
                include_str!("../../../../tools/jetlink/nx4_ccnc/px421/parallax-release.json"),
                "5d9a78502cf57effa31e17814e08aa63e3f4da45d361ced3661d6ef55d071633",
            ),
            (
                Grid8::NooV8,
                include_str!("../../../../tools/jetlink/nx4_ccnc/px420/noo-release.json"),
                "92dbe7e7309d9211f2232ca2a6d4e566fe9d6d326864eb043886b3a2b33d861a",
            ),
        ] {
            let release: serde_json::Value = serde_json::from_str(data).unwrap();
            assert_eq!(release["source_commit"], policy.source());
            assert_eq!(release["model"]["sha256"], PARALLAX_SHA);
            assert_eq!(release["bundle"]["sha256"], sha);
        }
        // V4.2.14 replaces weights on the 4.2.1 host for both current policies.
        assert_eq!(Grid8::NooV8R2.source(), Grid8::Px421.source());
    }

    #[test]
    fn replaced_weights_need_a_new_choice_without_blocking_the_next_update() {
        for old in crate::px420_wire::SUPERSEDED {
            let dir = tempfile::tempdir().unwrap();
            let cache = dir.path();
            fs::write(cache.join("orin-model"), jetson_pick::LS2_ID).unwrap();
            let saved = |key: &str| {
                let choice = Choice {
                    boot: "old".into(),
                    current: false,
                    requested: true,
                    local: true,
                    grid8: Some(key.into()),
                };
                store_json(cache, FILE, &choice).unwrap();
            };
            saved(old);
            assert_eq!(profile(cache), Profile::default());
            assert!(!local_request(cache).unwrap().to_px);
            assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::LS2_ID);
            return_ready(cache, jetson_pick::LS2_ID, true).unwrap();
            for id in [Grid8::Px421.id(), Grid8::NooV8R2.id()] {
                assert!(return_ready(cache, id, true).is_err());
            }
            saved("carrot_parallax_v999_bsd");
            assert!(return_ready(cache, jetson_pick::LS2_ID, true).is_err());
            // Live state recorded for the old weights is not an approval either.
            saved(old);
            let mut state = LocalBoot::read(cache).unwrap();
            state.active = true;
            state.active_grid8 = Some(old.into());
            store_json(cache, LocalBoot::FILE, &state).unwrap();
            assert_eq!(profile(cache).current_id, None);
            assert!(return_ready(cache, jetson_pick::LS2_ID, true).is_err());
        }
    }

    #[test]
    fn maintenance_returns_only_the_saved_live_model_whatever_the_base_is() {
        let bases = [
            ("ls2-nav-v2-a0:springbok-1-0:n16", jetson_pick::LS2_ID),
            ("springbok-1-0:n16-kr-t6w5:n16", jetson_pick::SPRINGBOK_ID),
            ("n16-kr-t6w5:default", jetson_pick::T6W5_ID),
            ("n16", "n16"),
            ("n16-kr-v8", "n16-kr-v8"),
            ("default", "default"),
        ];
        for (saved, base) in bases {
            let dir = tempfile::tempdir().unwrap();
            let cache = dir.path();
            fs::write(cache.join("orin-model"), saved).unwrap();
            for (_, id) in bases {
                assert_eq!(return_ready(cache, id, true).is_ok(), id == base);
            }
            for policy in Grid8::ALL {
                save_grid8(cache, policy.id(), true).unwrap();
                // Saved but not live yet: neither model is a baseline.
                assert!(return_ready(cache, policy.id(), true).is_err());
                assert!(return_ready(cache, base, true).is_err());
                let request = local_request(cache).unwrap();
                for _ in 0..2 {
                    assert!(LocalBoot::claim(cache, request, false).unwrap());
                }
                LocalBoot::set_active(cache, Some(policy)).unwrap();
                return_ready(cache, policy.id(), false).unwrap();
                assert!(!LocalBoot::claim(cache, request, false).unwrap());
                return_ready(cache, policy.id(), true).unwrap();
                assert!(LocalBoot::claim(cache, request, false).unwrap());
                for other in Grid8::ALL {
                    let ok = return_ready(cache, other.id(), true).is_ok();
                    assert_eq!(ok, other == policy);
                }
                assert!(return_ready(cache, base, true).is_err());
                // A rejected switch is never cleared by an update.
                LocalBoot::reject(cache, request).unwrap();
                assert!(return_ready(cache, policy.id(), true).is_err());
                assert!(LocalBoot::failed(cache, request).unwrap());
                LocalBoot::set_active(cache, None).unwrap();
            }
            assert_eq!(fs::read_to_string(cache.join("orin-model")).unwrap(), saved);
        }
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        fs::write(cache.join("orin-model"), "future-model:n16").unwrap();
        for id in ["future-model:n16", "n16", jetson_pick::LS2_ID] {
            assert!(return_ready(cache, id, true).is_err());
        }
    }

    #[test]
    fn blinkers_and_blindspots_use_independent_motion_bits() {
        for bits in 0u8..16 {
            let m = Motion {
                left: bits & 1 != 0,
                right: bits & 2 != 0,
                left_blindspot: bits & 4 != 0,
                right_blindspot: bits & 8 != 0,
                ..motion()
            };
            let sample = Sample {
                motion: m,
                pairs: vec![0; PIXELS / 2],
            };
            let mut slot = vec![0.; MOTION];
            assert_eq!(sample.pack(m.frame, &mut slot), Some(2));
            assert_eq!(slot[3], f32::from(bits));
        }
    }

    #[test]
    fn saved_420_choice_and_warmup_keep_split_noo_but_never_authorize_px421() {
        for old in [
            "carrot_parallax_v420_bsd",
            "carrot_springbock_noo_v8_px420_bsd",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let cache = dir.path();
            let mut state = LocalBoot::read(cache).unwrap();
            state.active = true;
            state.active_grid8 = Some(old.into());
            store_json(cache, LocalBoot::FILE, &state).unwrap();
            let choice = Choice {
                boot: state.boot,
                current: true,
                requested: true,
                local: true,
                grid8: Some(old.into()),
            };
            store_json(cache, FILE, &choice).unwrap();
            if old == Grid8::NooV8.capability() {
                assert_eq!(boot_profile(cache).requested_id, Some(Grid8::NooV8.id()));
                assert_eq!(profile(cache).current_id, Some(Grid8::NooV8.id()));
                assert!(local_request(cache).unwrap().to_px);
            } else {
                assert_eq!(boot_profile(cache), Profile::default());
                assert_eq!(profile(cache), Profile::default());
                assert!(!local_request(cache).unwrap().to_px);
            }
        }
    }

    #[test]
    fn persisted_407_noo_choice_and_warmed_state_cannot_approve_421() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        let old_id = Grid8::NooV8.id();
        let mut state = LocalBoot::read(cache).unwrap();
        state.active = true;
        state.active_grid8 = Some(old_id.into());
        store_json(cache, LocalBoot::FILE, &state).unwrap();
        fs::write(
            cache.join(FILE),
            br#"{"boot":"old","current":true,"requested":true,"local":true,"grid8":"springbock_noo_v8"}"#,
        ).unwrap();
        assert_eq!(profile(cache), Profile::default());
        assert!(!local_request(cache).unwrap().to_px);
        save_grid8(cache, old_id, true).unwrap();
        assert_eq!(profile(cache).requested_id, Some(old_id));
        assert_eq!(profile(cache).current_id, None);
        LocalBoot::set_active(cache, Some(Grid8::NooV8)).unwrap();
        assert_eq!(profile(cache).current_id, Some(old_id));
        let saved: Choice = serde_json::from_slice(&fs::read(cache.join(FILE)).unwrap()).unwrap();
        assert_eq!(saved.grid8.as_deref(), Some(Grid8::NooV8.capability()));
    }

    #[test]
    fn exact_grid8_tensor_identity() {
        let spec = spec().unwrap();
        assert_eq!(spec.sha256, crate::px420_wire::MODEL_SHA);
        assert_eq!(spec.nbytes, 766_236_295);
        assert_eq!(spec.reply_count().unwrap(), 2214);
        assert_eq!(spec.packed_count(Version::V2).unwrap(), 8487);
        assert!(spec.packed_count(Version::V3).is_err());
        let mut other = spec;
        other.checkpoint = None;
        assert!(other.validate().is_err());
        assert!(other.packed_count(Version::V2).is_err());
        assert!(Adapter::for_spec(&other).is_err());
    }

    #[test]
    fn legacy_choice_only_recovers_and_grid8_keeps_ls2_rollback_chain() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        let old = "ls2-nav-v2-a0:springbok-1-0:n16-kr-t6w5:n16-kr-v8";
        fs::write(cache.join("orin-model"), old).unwrap();
        fs::write(
            cache.join(FILE),
            br#"{"boot":"old","current":false,"requested":true,"local":true}"#,
        )
        .unwrap();
        assert_eq!(profile(cache), Profile::default());
        assert!(save(cache, true, true).is_err());
        assert!(save_grid8(cache, jetson_pick::PARALLAX_ID, true).is_err());
        assert!(save_grid8(cache, Grid8::Px421.id(), false).is_err());
        save_grid8(cache, Grid8::Px421.id(), true).unwrap();
        assert_eq!(profile(cache).requested_id, Some(Grid8::Px421.id()));
        assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::LS2_ID);
        LocalBoot::set_active(cache, Some(Grid8::Px421)).unwrap();
        save_grid8(cache, Grid8::NooV8.id(), true).unwrap();
        assert_eq!(profile(cache).requested_id, Some(Grid8::NooV8.id()));
        assert_eq!(profile(cache).current_id, Some(Grid8::Px421.id()));
        assert_eq!(jetson_pick::read(cache).unwrap(), Grid8::Px421.id());
        save(cache, false, true).unwrap();
        assert_eq!(profile(cache).requested_id, None);
        assert_eq!(profile(cache).current_id, Some(Grid8::Px421.id()));
        LocalBoot::set_active(cache, None).unwrap();
        assert_eq!(profile(cache), Profile::default());
        assert_eq!(fs::read_to_string(cache.join("orin-model")).unwrap(), old);
    }

    #[test]
    fn rejection_is_scoped_to_this_boot_and_exact_saved_request() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        save_grid8(cache, Grid8::Px421.id(), true).unwrap();
        let request = local_request(cache).unwrap();
        LocalBoot::reject(cache, request).unwrap();
        assert!(profile(cache).failed);
        let mut state = LocalBoot::read(cache).unwrap();
        state.boot = "old".into();
        store_json(cache, LocalBoot::FILE, &state).unwrap();
        assert!(!profile(cache).failed);
        save_grid8(cache, Grid8::NooV8.id(), true).unwrap();
        LocalBoot::reject(cache, request).unwrap();
        assert!(!profile(cache).failed);
        assert_eq!(profile(cache).requested_id, Some(Grid8::NooV8.id()));
    }

    #[test]
    fn retirement_does_not_overwrite_new_web_selection() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        save_grid8(cache, Grid8::NooV8.id(), true).unwrap();
        let stale = local_request(cache).unwrap();
        save_grid8(cache, Grid8::NooV8R2.id(), true).unwrap();
        assert!(matches!(retire_noo(cache, stale), Err(Error::Closed)));
        assert_eq!(profile(cache).requested_id, Some(Grid8::NooV8R2.id()));
    }

    #[test]
    fn calibrated_side_strips_and_luma_table_match_numpy() {
        // NumPy reference at c335f5e1 with mici / OS04C10, zero rpy and padded rows.
        let layout = [1344, 760, 1376];
        let luma: Vec<u8> = (0..layout[1] * layout[2])
            .map(|i| (i * 17 + (i / layout[2]) * 19) as u8)
            .collect();
        let mut sampler = SideSampler::default();
        let mut warp = [
            0.9346154, 0., 432.73846, 0., 0.9346154, 238.12538, 0., 0., 1.,
        ];
        let a = sampler.sample(motion(), &luma, layout, warp).unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(HALF_RANGE)),
            "70880b33656721584861ca078ccd1d8f5fa11244545cc10cf299f33dd47fbbc2"
        );
        let pixels: Vec<_> = a.pairs.iter().flat_map(|x| x.to_le_bytes()).collect();
        assert_eq!(
            format!("{:x}", Sha256::digest(pixels)),
            "0004cd62fbc1f222bc1ad619332f0f9f9ed51ed0ae3ed8ba141e518c566c8c65"
        );
        assert_eq!(
            sampler.sample(motion(), &luma, layout, warp).unwrap().pairs,
            a.pairs
        );
        warp[2] += 5.;
        assert_ne!(
            sampler.sample(motion(), &luma, layout, warp).unwrap().pairs,
            a.pairs
        );
        assert!(sampler
            .sample(motion(), &luma[..500], layout, warp)
            .is_none());
        assert!(sampler
            .sample(motion(), &luma, [2, 4, usize::MAX], warp)
            .is_none());
        assert!(sampler
            .sample(motion(), &luma, layout, [f32::NAN; 9])
            .is_none());
        assert!(sampler.sample(motion(), &luma, layout, [0.; 9]).is_none());
    }

    #[test]
    fn policy_answer_is_bound_to_the_request_and_never_reused() {
        let mut adapter = Adapter::for_spec(&spec().unwrap()).unwrap();
        let warped = vec![0; contract::WARPED_BYTES];
        let deadline = Deadline::after(std::time::Duration::from_secs(3)).unwrap();
        let mut reply = vec![0.01; REPLY];
        reply[PREFIX..PREFIX + 4].copy_from_slice(&[2., -1., 0.002, 1.]);
        let frame = motion().frame;
        for (mode, request_frame, expected) in
            [(2, frame, true), (0, frame, false), (2, frame + 1, false)]
        {
            let mut packed = adapter
                .prepare_session(&warped, [0.; 8], [1., 0.], [0.; 2], &[5.; 47], 8487)
                .unwrap();
            let sample = Sample {
                motion: Motion { mode, ..motion() },
                pairs: vec![0xabcd; PIXELS / 2],
            };
            adapter.set_sample(request_frame, &mut packed, Some(sample));
            if frame == request_frame {
                assert_eq!(
                    &packed[12..23],
                    &[
                        f32::from(mode.min(2)),
                        17.5,
                        0.0002,
                        2.,
                        0x1234 as f32,
                        0xabcd as f32,
                        1.,
                        0x2345 as f32,
                        0x6789 as f32,
                        0xabcd as f32,
                        1.
                    ]
                );
                assert!(packed[23..23 + 6400].iter().all(|v| *v == 0xabcd as f32));
                assert!(packed[23 + 6400..].iter().all(|v| *v == 0.));
            } else {
                assert!(packed[12..].iter().all(|v| *v == 0.));
            }
            let base = adapter.parse(&reply, deadline).unwrap();
            assert_eq!(base.noo_aux, None);
            assert_eq!(adapter.policy.is_some(), expected);
            if let Some(action) = adapter.policy {
                assert_eq!(
                    action,
                    Action {
                        mode: 2,
                        acceleration: -1.,
                        curvature: 0.002,
                        should_stop: true
                    }
                );
            }
            adapter.parse(&reply, deadline).unwrap();
            assert_eq!(adapter.policy, None);
        }
        for tail in [
            [2., 2.1, 0., 0.],
            [2., -3.51, 0., 0.],
            [2., 1., f32::NAN, 0.],
            [2., 0., 0., 2.],
            [1., 0., 0., 1.],
        ] {
            reply[PREFIX..PREFIX + 4].copy_from_slice(&tail);
            assert_eq!(Action::decode(2, &reply), None);
        }
        reply[PREFIX..PREFIX + 4].copy_from_slice(&[1., 0., 0.002, 1.]);
        assert_eq!(Action::decode(1, &reply), None);
        adapter.reset();
        assert!(adapter.parse(&reply[..PREFIX], deadline).is_err());
        assert!(adapter.policy.is_none());
    }
}
