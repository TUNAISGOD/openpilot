//! Pinned Personal 3.10.4. The camera ONNX alone cannot identify the policy.
//! See ajouatom/openpilot c335f5e1, jetlink/parallax_wire.py and parallax/vision/side.py.
use crate::{jetson_pick::PARALLAX_SHA, model_spec::ModelSpec, Error};
use std::{fs, io::Write, path::Path};

pub(crate) const CAPABILITY: &str = "carrot_parallax_v3104";
pub(crate) const SPEC_SHA: &str =
    "50f643820370cb61799f1c871b71ee3753ba517cc5e00a5813b1065a84cd2900";
pub(crate) const SOURCE: &str = "c335f5e14a242a2ea9f72f8769b19626d6877173";
pub(crate) const NX4_BASE: &str = "84087a5b78118acc40234bfd8ef64235421f1aab";
const RELEASE: &[u8] = include_bytes!("../data/parallax-release.json");
const DEFAULT_RELEASE: &[u8] = include_bytes!("../data/host_release.json");
const FILE: &str = "parallax-personal-v3104";
pub(crate) const PREFIX: usize = 2066;
pub(crate) const REPLY: usize = PREFIX + 4;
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

/// Official releases change at boot. The NX4 extension negotiates a parked
/// choice independently of the LS2 selection, rollback chain and fault markers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub current: bool,
    pub requested: bool,
    pub local: bool,
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    boot: String,
    current: bool,
    requested: bool,
    #[serde(default)]
    local: bool,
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
            to_px: choice.requested,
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

fn read_at(cache: &Path, boot: &str) -> std::io::Result<Profile> {
    let Some(choice) = read_choice(cache)?.0 else {
        return Ok(Profile::default());
    };
    Ok(Profile {
        current: if choice.local && choice.requested {
            true
        } else if boot == choice.boot {
            choice.current
        } else {
            choice.requested
        },
        requested: choice.requested,
        local: choice.local && (choice.requested || (boot == choice.boot && choice.current)),
    })
}

/// Effective target, independent of the runtime that actually warmed up.
pub(crate) fn boot_profile(cache: &Path) -> Profile {
    boot_id()
        .and_then(|boot| read_at(cache, &boot))
        .unwrap_or_default()
}

pub fn profile(cache: &Path) -> Profile {
    let mut profile = boot_profile(cache);
    if profile.current && profile.local {
        profile.current = LocalBoot::read(cache).is_ok_and(|state| state.active);
        profile.local = profile.current || profile.requested;
    }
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

    pub(crate) fn claim(cache: &Path, request: LocalRequest) -> std::io::Result<bool> {
        let mut state = Self::read(cache)?;
        if state.request != request {
            state.request = request;
            state.to_px = 0;
            state.to_base = 0;
        }
        let attempts = if request.to_px {
            &mut state.to_px
        } else {
            &mut state.to_base
        };
        // The first request may only retire a session that already saw frames.
        if *attempts >= 2 {
            return Ok(false);
        }
        *attempts += 1;
        store_json(cache, Self::FILE, &state)?;
        Ok(true)
    }

    pub(crate) fn set_active(cache: &Path, active: bool) -> std::io::Result<()> {
        let mut state = Self::read(cache)?;
        if state.active != active {
            state.active = active;
            store_json(cache, Self::FILE, &state)?;
        }
        Ok(())
    }
}

pub fn save(cache: &Path, requested: bool, parked: bool) -> Result<(), Error> {
    if !parked {
        return Err(Error::Contract("orin_park_required"));
    }
    let boot = boot_id()?;
    let mut current = read_at(cache, &boot)?;
    if requested && current.local {
        // A previous local cancellation retains its old boot target while
        // the base comes back. Never turn a later official pick into live PX.
        if current.requested || LocalBoot::read(cache)?.active {
            return Err(Error::Contract("nx4_link_required"));
        }
        current = Profile::default();
    }
    store(
        cache,
        boot,
        current,
        requested,
        current.local && current.current,
    )
}

pub fn save_local(cache: &Path, parked: bool) -> Result<(), Error> {
    if !parked {
        return Err(Error::Contract("orin_park_required"));
    }
    let boot = boot_id()?;
    let current = read_at(cache, &boot)?;
    if current.current && !current.local {
        return Err(Error::Contract("parallax_reboot"));
    }
    store(cache, boot, current, true, true)
}

fn store(
    cache: &Path,
    boot: String,
    profile: Profile,
    requested: bool,
    local: bool,
) -> Result<(), Error> {
    store_json(
        cache,
        FILE,
        &Choice {
            boot,
            current: profile.current,
            requested,
            local,
        },
    )
    .map_err(Into::into)
}

fn store_json(cache: &Path, name: &str, value: &impl serde::Serialize) -> std::io::Result<()> {
    fs::create_dir_all(cache)?;
    let mut file = tempfile::NamedTempFile::new_in(cache)?;
    file.write_all(&serde_json::to_vec(value)?)?;
    file.as_file().sync_all()?;
    file.persist(cache.join(name))
        .map_err(|error| error.error)?;
    fs::File::open(cache)?.sync_all()?;
    Ok(())
}

pub(crate) fn release(cache: &Path) -> &'static [u8] {
    // The NX4 extension is selected after V8 boot approval, never via the official PX updater.
    let profile = boot_profile(cache);
    if profile.current && !profile.local {
        RELEASE
    } else {
        DEFAULT_RELEASE
    }
}

pub(crate) fn device_release() -> &'static [u8] {
    let cache = std::env::var_os("JETLINK_MODEL_CACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/data/jetlink".into());
    release(&cache)
}

#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub mode: u8,
    pub speed: f32,
    pub curvature: f32,
    pub left: bool,
    pub right: bool,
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
        let &[actual, acceleration, curvature, stop] = reply.get(PREFIX..)? else {
            return None;
        };
        if !(1..=3).contains(&mode)
            || actual != f32::from(mode.min(2))
            || !(-3.5..=2.).contains(&acceleration)
            || !curvature.is_finite()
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
        if m.frame != frame || slot.len() != MOTION {
            return None;
        }
        slot[..4].copy_from_slice(&[
            f32::from(m.mode.min(2)),
            m.speed,
            m.curvature,
            f32::from(u8::from(m.left) | (u8::from(m.right) << 1)),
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
            || motion.mode > 3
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
            mode: 3,
            frame: 0x1234_abcd,
            eof: 0x0001_2345_6789_abcd,
            speed: 17.5,
            curvature: 0.0002,
            left: false,
            right: true,
        }
    }

    #[test]
    fn exact_signed_runtime_and_tensor_identity() {
        let manifest: serde_json::Value = serde_json::from_slice(RELEASE).unwrap();
        let spec = spec().unwrap();
        assert_eq!(manifest["source_commit"], SOURCE);
        assert_eq!(manifest["model"]["sha256"], spec.sha256);
        assert_eq!(manifest["model"]["size"], spec.nbytes);
        assert_eq!(manifest["storage_format"], 1);
        assert_eq!(spec.packed_count(Version::V2).unwrap(), 8487);
        assert!(spec.packed_count(Version::V3).is_err());
        let mut other = spec;
        other.checkpoint = None;
        assert!(other.validate().is_err());
        assert!(other.packed_count(Version::V2).is_err());
        assert!(Adapter::for_spec(&other).is_err());
    }

    #[test]
    fn next_boot_only_and_previous_ls2_chain_survives_cancellation_and_return() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        let old = "ls2-nav-v2-a0:springbok-1-0:n16-kr-t6w5:n16-kr-v8";
        fs::write(cache.join("orin-model"), old).unwrap();
        fs::write(cache.join("parallax-3.10.2-draft"), "mode2").unwrap();
        assert_eq!(profile(cache), Profile::default());
        assert!(save(cache, true, false).is_err());
        save(cache, true, true).unwrap();
        assert_eq!(release(cache), DEFAULT_RELEASE);
        assert!(read_at(cache, "new_boot").unwrap().current);
        save(cache, false, true).unwrap();
        assert!(!read_at(cache, "new_boot").unwrap().current);
        fs::write(
            cache.join(FILE),
            br#"{"boot":"old","current":false,"requested":true}"#,
        )
        .unwrap();
        assert_eq!(release(cache), RELEASE);
        assert_eq!(jetson_pick::read(cache).unwrap(), jetson_pick::PARALLAX_ID);
        assert_eq!(
            jetson_pick::base_choice(cache).unwrap(),
            jetson_pick::LS2_ID
        );
        save(cache, false, true).unwrap();
        assert_eq!(release(cache), RELEASE);
        assert!(!read_at(cache, "new_boot").unwrap().current);
        assert_eq!(fs::read_to_string(cache.join("orin-model")).unwrap(), old);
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
        reply[PREFIX..].copy_from_slice(&[2., -1., 0.002, 1.]);
        let frame = motion().frame;
        for (mode, request_frame, expected) in
            [(3, frame, true), (0, frame, false), (2, frame + 1, false)]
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
                        mode: 3,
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
            reply[PREFIX..].copy_from_slice(&tail);
            assert_eq!(Action::decode(3, &reply), None);
        }
        reply[PREFIX..].copy_from_slice(&[1., 0., 0.002, 1.]);
        assert_eq!(Action::decode(1, &reply), None);
        adapter.reset();
        assert!(adapter.parse(&reply[..PREFIX], deadline).is_err());
        assert!(adapter.policy.is_none());
    }
}
