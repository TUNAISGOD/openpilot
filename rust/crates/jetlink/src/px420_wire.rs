//! Jetlink v2 Grid8 codec. The r2 graph is distinct from the two split policies.
//! Standalone PX V4.2.14 (32af7d9ef) and the original split NOO v8 (97bd415b4).
//! Run independently with rustc --edition=2021 --test px420_wire.rs.

pub const MODEL_SHA: &str = "74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9";
pub const SPEC_SHA: &str = "50f643820370cb61799f1c871b71ee3753ba517cc5e00a5813b1065a84cd2900";
pub const R2_MODEL_SHA: &str = "0e42a00ec008efcce119cbafecf3f4924102316671b2625ca919a4bf8f5ba030";
pub const R2_SPEC_SHA: &str = "971d000842c000f152a1cf8d592e11c16b27ad74f2dfc66f4fda53e4b6aa1b23";
pub const R2_PLAN_SHA: &str = "59ff64e15c9d6271268b50298b9a29e82d80146a9282e3153bd5efea2df6aafa";
pub const R2_PLAN_KEY: &str = "tuna_nx4_r2_plan_sha256";

pub fn grid8_model(sha: &str) -> bool {
    matches!(sha, MODEL_SHA | R2_MODEL_SHA)
}

// Older sources are recognized only for parked recovery to the base host.
pub(crate) const PX407_SOURCE: &str = "4118bbfde0cc1e13729d9d25672e9e75acd39d21";
pub(crate) const NOO407_SOURCE: &str = "70aafcf42002c02c6d75364876b08ebaa63cc92a";
pub(crate) const PX420_SOURCE: &str = "6d4f9e6f251c6a53c878c83699210269f408e822";
pub(crate) const R2_PX420_SOURCE: &str = "8259e3e08d88c8cd92d128e48feec5351acb3869";
/// Saved choices for the previous weights. They never select a V4.2.14 policy.
pub(crate) const SUPERSEDED: [&str; 8] = [
    "carrot_parallax_v421_bsd",
    "carrot_springbock_noo_v8_r2_px420_bsd",
    "carrot_parallax_v429_bsd",
    "carrot_springbock_noo_v8_r2_px429_bsd",
    "carrot_parallax_v4211_bsd",
    "carrot_springbock_noo_v8_r2_px4211_bsd",
    "carrot_parallax_v4212_bsd",
    "carrot_springbock_noo_v8_r2_px4212_bsd",
];
pub const BASE: usize = 12;
pub const MOTION: usize = 10 + 1 + 6400 + 16 * 128 + 16;
pub const SPEED: usize = BASE + MOTION;
pub const ROUTE: usize = SPEED + 1;
pub const COMMAND: usize = ROUTE + 4;
pub const PIXELS: usize = COMMAND + 47;
pub const PREFIX: usize = 2066;
pub const ACTION_END: usize = PREFIX + 4;
pub const SCENE_SIZE: usize = 5 + 20 + 20 + 4 + 10 + 10 + 3 + 72;
pub const REPLY: usize = ACTION_END + SCENE_SIZE;
pub const LEAD_SECONDS: [u8; 6] = [0, 2, 4, 6, 8, 10];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Px421,
    NooV8,
    NooV8R2,
}

impl Profile {
    pub const ALL: [Self; 3] = [Self::Px421, Self::NooV8, Self::NooV8R2];

    pub const fn noo(self) -> bool {
        matches!(self, Self::NooV8 | Self::NooV8R2)
    }

    pub const fn model(self) -> &'static str {
        match self {
            Self::NooV8R2 => R2_MODEL_SHA,
            _ => MODEL_SHA,
        }
    }

    pub const fn spec_sha(self) -> &'static str {
        match self {
            Self::NooV8R2 => R2_SPEC_SHA,
            _ => SPEC_SHA,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Px421 => "parallax421",
            Self::NooV8 => "springbock_noo_v8",
            Self::NooV8R2 => "springbock_noo_v8_r2",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub const fn source(self) -> &'static str {
        match self {
            // Both share the pinned 4.2.1 host. Its PX weights, records and unused
            // map input are V4.2.14, which the versioned capability identifies.
            Self::Px421 | Self::NooV8R2 => "a13462183fecceab35199ae8169fa4d896ede6a1",
            Self::NooV8 => "8259e3e08d88c8cd92d128e48feec5351acb3869",
        }
    }

    pub const fn capability(self) -> &'static str {
        match self {
            Self::Px421 => "carrot_parallax_v4214_bsd",
            Self::NooV8 => "carrot_springbock_noo_v8_px420_bsd",
            Self::NooV8R2 => "carrot_springbock_noo_v8_r2_px4214_bsd",
        }
    }

    pub fn packed_count(self) -> usize {
        match self {
            Self::Px421 => SPEED,
            Self::NooV8 | Self::NooV8R2 => PIXELS + 32768,
        }
    }

    /// All policies share the reply size. Bind
    /// each connection to exactly one matching policy in the HELLO response.
    pub fn negotiate(
        self,
        version: u8,
        stateful_v2: bool,
        model: &str,
        spec: &str,
        hello: &[(&str, &str)],
    ) -> Option<Session> {
        let mut policies = hello.iter().copied().filter(|(name, _)| {
            name.starts_with("carrot_parallax_") || name.starts_with("carrot_springbock_noo_")
        });
        if version != 2
            || !stateful_v2
            || model != self.model()
            || spec != self.spec_sha()
            || policies.next() != Some((self.capability(), self.spec_sha()))
            || (self == Self::NooV8R2
                && !hello
                    .iter()
                    .filter(|(k, _)| *k == R2_PLAN_KEY)
                    .copied()
                    .eq([(R2_PLAN_KEY, R2_PLAN_SHA)]))
            || policies.next().is_some()
        {
            return None;
        }
        Some(Session {
            profile: self,
            last: None,
            pending: None,
        })
    }
}

#[derive(Debug, PartialEq)]
pub struct Forecast {
    /// Actual wire mode. Automatic selection must resolve to 1 or 2 before packing.
    pub mode: u8,
    pub acceleration: f32,
    pub curvature: f32,
    pub should_stop: bool,
}

/// For display only. Each lead has six [x, y, velocity, acceleration] samples.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub x: [f32; 5],
    pub lane_y: [[f32; 5]; 4],
    pub lane_std: [[f32; 5]; 4],
    pub lane_prob: [f32; 4],
    pub edge_y: [[f32; 5]; 2],
    pub edge_std: [[f32; 5]; 2],
    pub lead_prob: [f32; 3],
    pub lead: [[[f32; 4]; 6]; 3],
}

impl Scene {
    pub(crate) fn decode(v: &[f32]) -> Option<Self> {
        // The enclosing reply has already been checked for length and finiteness.
        if !v[..5].windows(2).all(|x| x[0] < x[1])
            || v[25..45].iter().chain(&v[59..69]).any(|&x| x < 0.)
            || v[45..49]
                .iter()
                .chain(&v[69..72])
                .any(|x| !(0.0..=1.0).contains(x))
        {
            return None;
        }
        Some(Self {
            x: v[..5].try_into().ok()?,
            lane_y: v[5..25].as_chunks::<5>().0.try_into().ok()?,
            lane_std: v[25..45].as_chunks::<5>().0.try_into().ok()?,
            lane_prob: v[45..49].try_into().ok()?,
            edge_y: v[49..59].as_chunks::<5>().0.try_into().ok()?,
            edge_std: v[59..69].as_chunks::<5>().0.try_into().ok()?,
            lead_prob: v[69..72].try_into().ok()?,
            lead: v[72..]
                .as_chunks::<4>()
                .0
                .as_chunks::<6>()
                .0
                .try_into()
                .ok()?,
        })
    }
}

#[derive(Debug, PartialEq)]
pub struct Reply<'a> {
    pub stock: &'a [f32],
    pub forecast: Option<Forecast>,
    pub display: Option<Scene>,
}

fn limb(x: f32) -> bool {
    x == f32::from(x as u16)
}

fn counter(v: &[f32]) -> u64 {
    v.iter().fold(0, |n, &x| (n << 16) | x as u64)
}

fn zero(v: &[f32]) -> bool {
    v.iter().all(|&x| x == 0.)
}

fn valid_motion(frame: u32, m: &[f32], traffic: &[f32]) -> bool {
    let side = &m[11..6411];
    let audio = m[6411..8459].chunks_exact(128);
    matches!(traffic, [1., 0.] | [0., 1.])
        && matches!(m[0], 0. | 1. | 2.)
        && m[1] >= 0.
        && limb(m[3])
        && m[3] <= 15.
        && m[4..10].iter().copied().all(limb)
        && counter(&m[4..6]) == u64::from(frame)
        && counter(&m[6..10]) != 0
        && match m[10] {
            0. => zero(side),
            1. => side.iter().copied().all(limb),
            _ => false,
        }
        && audio
            .zip(&m[8459..])
            .all(|(row, &flag)| flag == 1. || (flag == 0. && zero(row)))
}

pub struct Session {
    profile: Profile,
    // Last real camera frame, EOF timestamp and number of motion ticks.
    last: Option<(u32, u64, u32)>,
    pending: Option<(u32, u8)>,
}

/// A validated view of one IPC frame. Encode straight into the reusable
/// FunctionFS tail, without building and copying a second 34–100 kB packet.
pub struct Payload<'a> {
    scalars: &'a [f32],
    map: &'a [f32],
}

impl Payload<'_> {
    pub fn nbytes(&self) -> usize {
        std::mem::size_of_val(self.scalars) + self.map.len() * 2
    }

    pub fn append_to(&self, out: &mut Vec<u8>) {
        let start = out.len();
        out.resize(start + self.nbytes(), 0);
        let (head, pixels) = out[start..].split_at_mut(std::mem::size_of_val(self.scalars));
        for (dest, x) in head.as_chunks_mut::<4>().0.iter_mut().zip(self.scalars) {
            *dest = x.to_le_bytes();
        }
        for (dest, &x) in pixels.as_chunks_mut::<2>().0.iter_mut().zip(self.map) {
            *dest = (x as u16).to_le_bytes();
        }
    }
}

impl Session {
    pub fn reset(&mut self) {
        self.last = None;
        self.pending = None;
    }

    /// A retired reply clears last, so even a contiguous camera tick must
    /// reset all five remote queues. The first-frame guard still applies.
    pub fn needs_camera_reset(&self, frame: u32, packed: &[f32]) -> bool {
        self.profile == Profile::NooV8R2
            && self.last.is_none_or(|(prev, time, _)| {
                prev.checked_add(1) != Some(frame)
                    || !packed.get(BASE + 6..BASE + 10).is_some_and(|limbs| {
                        counter(limbs)
                            .checked_sub(time)
                            .is_some_and(|dt| (35_000_000..=65_000_000).contains(&dt))
                    })
            })
    }

    /// After the synthetic NOO warmup, send the all-zero reset request.
    /// Inspect the raw tail before any eligibility filtering can hide stale data.
    pub fn finish_warmup_reset(&mut self, frame: u32, row: &[f32]) -> bool {
        let cleared =
            self.last.is_none() && self.finish(frame, 0, 0, row).is_some() && zero(&row[PREFIX..]);
        self.reset();
        cleared
    }

    /// Packed scalars only, after the warped image. Use uncompressed v2
    /// transport. The IPC map is float32, the optional USB map is LE uint16.
    pub fn prepare<'a>(&mut self, frame: u32, packed: &'a [f32]) -> Option<Payload<'a>> {
        let last = self.last.take();
        if self.pending.take().is_some() || packed.len() != self.profile.packed_count() {
            return None;
        }
        let (scalars, map) = match self.profile {
            Profile::Px421 => (packed, &[][..]),
            Profile::NooV8 | Profile::NooV8R2 => {
                let (head, map) = packed.split_at(PIXELS);
                let route = &head[ROUTE..COMMAND];
                if head[SPEED] < 0. || !route.iter().copied().all(limb) {
                    return None;
                }
                if zero(route) {
                    if !zero(map) {
                        return None;
                    }
                    (head, &[][..])
                } else {
                    if !map.iter().copied().all(limb) {
                        return None;
                    }
                    (head, map)
                }
            }
        };
        // Map pixels were already checked above for exact uint16 or zero.
        if !scalars.iter().all(|x| x.is_finite()) {
            return None;
        }
        let m = &packed[BASE..SPEED];
        let mut mode = 0;
        if !zero(m) {
            if !valid_motion(frame, m, &packed[8..10]) {
                return None;
            }
            let eof = counter(&m[6..10]);
            let mut ticks = 1;
            if let Some((prev, time, count)) = last {
                let step = frame.checked_sub(prev)?;
                let elapsed = eof.checked_sub(time)?;
                if step == 0
                    || elapsed == 0
                    || (self.profile == Profile::NooV8R2
                        && (step != 1 || !(35_000_000..=65_000_000).contains(&elapsed)))
                {
                    return None;
                }
                // Host V4Context(max_bridge=1) can hold a single missing tick.
                let n = u64::from(step);
                if step <= 2 && (35_000_000 * n..=65_000_000 * n).contains(&elapsed) {
                    ticks = (count + step).min(31);
                }
            }
            self.last = Some((frame, eof, ticks));
            if ticks == 31 {
                mode = m[0] as u8;
            }
        }
        self.pending = Some((frame, mode));
        Some(Payload { scalars, map })
    }

    /// Consume exactly once, after matching the transport sequence. Recheck
    /// current eligibility at publication (0 if disengaged). Synthetic warmup
    /// sessions must be reset before the first live request.
    pub fn finish<'a>(
        &mut self,
        frame: u32,
        eligible_mode: u8,
        elapsed_ns: u64,
        row: &'a [f32],
    ) -> Option<Reply<'a>> {
        let (expected, mode) = self.pending.take()?;
        if frame != expected
            || row.len() != REPLY
            || !row.iter().all(|x| x.is_finite())
            || (self.profile == Profile::NooV8R2 && elapsed_ns >= 50_000_000)
        {
            self.reset();
            return None;
        }
        let mut reply = Reply {
            stock: &row[..PREFIX],
            forecast: None,
            display: None,
        };
        let [actual, acceleration, curvature, stop] = row[PREFIX..ACTION_END].try_into().ok()?;
        if mode != 0
            && eligible_mode == mode
            && elapsed_ns < 50_000_000
            && actual == f32::from(mode)
            && (-3.5..=2.).contains(&acceleration)
            && (-0.2..=0.2).contains(&curvature)
            && (mode == 2 || curvature == 0.)
            && matches!(stop, 0. | 1.)
        {
            reply.forecast = Some(Forecast {
                mode,
                acceleration,
                curvature,
                should_stop: stop == 1.,
            });
            reply.display = Scene::decode(&row[ACTION_END..]);
        }
        if self.profile == Profile::NooV8R2
            && ((mode == 0 && !zero(&row[PREFIX..]))
                || (mode != 0 && (reply.forecast.is_none() || reply.display.is_none())))
        {
            self.reset();
            return None;
        }
        Some(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Profile::*;

    fn session(profile: Profile) -> Session {
        profile
            .negotiate(
                2,
                true,
                profile.model(),
                profile.spec_sha(),
                &[
                    (profile.capability(), profile.spec_sha()),
                    (R2_PLAN_KEY, R2_PLAN_SHA),
                ],
            )
            .unwrap()
    }

    fn input(frame: u32, mode: u8) -> Vec<f32> {
        let mut p = vec![0.; Px421.packed_count()];
        p[8] = 1.;
        p[BASE] = mode.into();
        p[BASE + 1] = 6.;
        let eof = 1_000_000_000 + u64::from(frame) * 50_000_000;
        for (i, value) in [
            u64::from(frame) >> 16,
            u64::from(frame),
            eof >> 48,
            eof >> 32,
            eof >> 16,
            eof,
        ]
        .iter()
        .enumerate()
        {
            p[BASE + 4 + i] = (*value as u16).into();
        }
        p
    }

    fn response() -> Vec<f32> {
        let mut r = vec![0.; REPLY];
        r[PREFIX..ACTION_END].copy_from_slice(&[2., -1., 0.003, 1.]);
        let s = &mut r[ACTION_END..];
        s[..5].copy_from_slice(&[0., 6.75, 18.75, 36.75, 60.75]);
        s[69..72].copy_from_slice(&[0.3, 0.5, 0.9]);
        for (i, x) in s[72..].iter_mut().enumerate() {
            *x = i as f32;
        }
        r
    }

    #[test]
    fn r2_requires_exact_plan_and_an_exclusive_capability() {
        let key = (NooV8R2.capability(), R2_SPEC_SHA);
        let pin = (R2_PLAN_KEY, R2_PLAN_SHA);
        for bad in [
            vec![key],
            vec![key, pin, pin],
            vec![key, (R2_PLAN_KEY, SPEC_SHA)],
            vec![key, pin, (NooV8.capability(), SPEC_SHA)],
            vec![(NooV8R2.capability(), SPEC_SHA), pin],
        ] {
            assert!(NooV8R2
                .negotiate(2, true, R2_MODEL_SHA, R2_SPEC_SHA, &bad)
                .is_none());
        }
        for other in [NooV8, Px421] {
            assert!(other
                .negotiate(2, true, R2_MODEL_SHA, R2_SPEC_SHA, &[key, pin])
                .is_none());
            assert!(NooV8R2
                .negotiate(2, true, MODEL_SHA, SPEC_SHA, &[key, pin])
                .is_none());
        }
        assert!(NooV8R2
            .negotiate(3, true, R2_MODEL_SHA, R2_SPEC_SHA, &[key, pin])
            .is_none());
    }

    #[test]
    fn r2_rejects_late_stale_or_discontinuous_history() {
        let mut s = session(NooV8R2);
        let packed = |id| {
            let mut v = input(id, 2);
            v.resize(NooV8R2.packed_count(), 0.);
            v
        };
        let zero = vec![0.; REPLY];
        s.prepare(0, &packed(0)).unwrap();
        assert!(s.finish(0, 2, 50_000_000, &zero).is_none());
        s.prepare(0, &packed(0)).unwrap();
        assert!(s.finish(0, 2, 1, &response()).is_none());
        s.prepare(0, &packed(0)).unwrap();
        assert!(s.finish(0, 2, 49_999_999, &zero).is_some());
        assert!(!s.needs_camera_reset(1, &packed(1)));
        assert!(s.needs_camera_reset(2, &packed(2)));
        assert!(s.prepare(2, &packed(2)).is_none());
        s.reset();
        for id in 2..32 {
            s.prepare(id, &packed(id)).unwrap();
            assert!(s.finish(id, 2, 1, &zero).is_some());
        }
        let mut row = response();
        row[ACTION_END + 1] = 0.;
        s.prepare(32, &packed(32)).unwrap();
        assert!(s.finish(32, 2, 1, &row).is_none());
    }

    #[test]
    fn no_policy_inference_from_common_graph_or_reply_shape() {
        assert_eq!(
            (SPEED, PIXELS, NooV8.packed_count(), REPLY),
            (8487, 8539, 41307, 2214)
        );
        for (a, b) in [(Px421, NooV8), (NooV8, Px421)] {
            let hello = [(a.capability(), SPEC_SHA)];
            for (ver, state, model, spec) in [
                (3, true, MODEL_SHA, SPEC_SHA),
                (2, false, MODEL_SHA, SPEC_SHA),
                (2, true, "wrong", SPEC_SHA),
                (2, true, MODEL_SHA, "wrong"),
            ] {
                assert!(a.negotiate(ver, state, model, spec, &hello).is_none());
            }
            for other in [
                (b.capability(), SPEC_SHA),
                ("carrot_parallax_v3104", SPEC_SHA),
                ("carrot_parallax_v407", SPEC_SHA),
                ("carrot_parallax_v407_grid8", SPEC_SHA),
                ("carrot_springbock_noo_v8_px407_grid8", SPEC_SHA),
                ("carrot_parallax_v420_bsd", SPEC_SHA),
                ("carrot_parallax_v421_bsd", SPEC_SHA),
                ("carrot_parallax_v429_bsd", SPEC_SHA),
                ("carrot_parallax_v4210_bsd", SPEC_SHA),
                ("carrot_parallax_v4211_bsd", SPEC_SHA),
                ("carrot_parallax_v4212_bsd", SPEC_SHA),
                ("carrot_parallax_v4213_bsd", SPEC_SHA),
                ("carrot_springbock_noo_v8_px421_bsd", SPEC_SHA),
                ("carrot_springbock_noo_v8_px429_bsd", SPEC_SHA),
                ("carrot_springbock_noo_v8_px4211_bsd", SPEC_SHA),
                ("carrot_springbock_noo_v8_px4212_bsd", SPEC_SHA),
                ("carrot_springbock_noo_v8_px4213_bsd", SPEC_SHA),
                ("carrot_springbock_noo_v8_px4214_bsd", SPEC_SHA),
                ("carrot_springbock_noo_v8_px407_3", SPEC_SHA),
                (a.capability(), "wrong"),
            ] {
                assert!(a
                    .negotiate(2, true, MODEL_SHA, SPEC_SHA, &[other])
                    .is_none());
                assert!(a
                    .negotiate(2, true, MODEL_SHA, SPEC_SHA, &[hello[0], other])
                    .is_none());
            }
            let mut s = session(a);
            assert!(s.prepare(0, &vec![0.; b.packed_count()]).is_none());
            s.prepare(0, &vec![0.; a.packed_count()]).unwrap();
            assert!(s.finish(0, 2, 1, &[0.; 2070]).is_none());
        }
    }

    #[test]
    fn noo_map_is_optional_and_independent_of_motion() {
        let mut p = vec![0.; NooV8.packed_count()];
        p[SPEED] = 1.5;
        p[COMMAND + 10] = 1.;
        let encode = |p: &[f32]| {
            let mut bytes = Vec::new();
            session(NooV8).prepare(0, p)?.append_to(&mut bytes);
            Some(bytes)
        };
        assert_eq!(encode(&p).unwrap().len(), 34156);
        p[PIXELS] = 0xabcd as f32;
        assert!(encode(&p).is_none());
        p[ROUTE + 3] = 1.;
        p[PIXELS + 32767] = 65535.;
        let bytes = encode(&p).unwrap();
        assert_eq!(bytes.len(), 99692);
        assert_eq!(&bytes[34156..34158], &[0xcd, 0xab]);
        assert_eq!(&bytes[99690..], &[255, 255]);
        assert_eq!(&bytes[SPEED * 4..ROUTE * 4], &1.5f32.to_le_bytes());
        for (i, x) in [
            (SPEED, -1.),
            (ROUTE, 0.5),
            (PIXELS, -1.),
            (PIXELS, 65536.),
            (PIXELS, 1.5),
            (PIXELS, f32::NAN),
            (PIXELS, f32::INFINITY),
            (COMMAND, f32::NAN),
        ] {
            let mut bad = p.clone();
            bad[i] = x;
            assert!(encode(&bad).is_none());
        }
        let mut s = session(NooV8);
        s.prepare(0, &p).unwrap();
        assert!(s.finish(0, 2, 1, &response()).unwrap().forecast.is_none());
    }

    #[test]
    fn bsd_signal_word_survives_px421_and_original_noo_map_transitions() {
        assert_eq!(Px421.id(), "parallax421");
        assert_eq!(NooV8.id(), "springbock_noo_v8");
        assert_eq!(Px421.capability(), "carrot_parallax_v4214_bsd");
        assert_eq!(NooV8.capability(), "carrot_springbock_noo_v8_px420_bsd");
        assert_eq!(
            NooV8R2.capability(),
            "carrot_springbock_noo_v8_r2_px4214_bsd"
        );
        for old in SUPERSEDED {
            assert!(Profile::ALL.iter().all(|p| p.capability() != old));
        }
        assert_ne!(NooV8R2.source(), R2_PX420_SOURCE);
        assert!(Profile::from_id("parallax407").is_none());
        assert!(Profile::from_id("parallax420").is_none());
        assert_ne!(Px421.source(), PX420_SOURCE);
        assert_ne!(Px421.source(), PX407_SOURCE);
        assert_ne!(NooV8.source(), NOO407_SOURCE);
        let mut tx = Vec::with_capacity(100_000);
        let ptr = tx.as_ptr();
        for policy in Profile::ALL {
            let mut s = session(policy);
            for bits in 0..16 {
                let mut p = input(bits, 2);
                p[BASE + 3] = bits as f32;
                p.resize(policy.packed_count(), 0.);
                let with_map = policy.noo() && bits % 2 == 0;
                if with_map {
                    p[ROUTE + 3] = 1.;
                    for (i, pair) in p[PIXELS..].iter_mut().enumerate() {
                        *pair = ((i * 17) & 65535) as f32;
                    }
                }
                let payload = s.prepare(bits, &p).unwrap();
                tx.clear();
                tx.extend_from_slice(b"frame");
                payload.append_to(&mut tx);
                assert_eq!(ptr, tx.as_ptr());
                assert_eq!(&tx[..5], b"frame");
                let end = if policy.noo() { PIXELS } else { SPEED };
                let mut reference: Vec<u8> =
                    p[..end].iter().flat_map(|x| x.to_le_bytes()).collect();
                if with_map {
                    reference.extend(p[PIXELS..].iter().flat_map(|&x| (x as u16).to_le_bytes()));
                }
                assert_eq!(payload.nbytes(), reference.len());
                assert_eq!(&tx[5..], &reference);
                let row = if policy == NooV8R2 {
                    vec![0.; REPLY]
                } else {
                    response()
                };
                assert!(s.finish(bits, 2, 1, &row).unwrap().forecast.is_none());
            }
        }
    }

    #[test]
    fn motion_flags_and_sensor_masks_are_strict() {
        let frame = 0x1234_abcd;
        let p = input(frame, 2);
        assert_eq!(session(Px421).prepare(frame, &p).unwrap().nbytes(), 33948);
        assert!(session(Px421).prepare(frame + 1, &p).is_none());
        for (i, x) in [
            (0, 3.),
            (1, -1.),
            (2, f32::INFINITY),
            (3, -1.),
            (3, 3.5),
            (3, 16.),
            (4, 0.5),
            (10, 2.),
            (11, 1.),
            (6411, 1.),
            (8459, 2.),
        ] {
            let mut bad = p.clone();
            bad[BASE + i] = x;
            assert!(session(Px421).prepare(frame, &bad).is_none());
        }
        let mut p = p;
        for i in [10, 11, 6411, 8459] {
            p[BASE + i] = 1.;
        }
        assert!(session(Px421).prepare(frame, &p).is_some());
        p[BASE + 11] = 1.5;
        assert!(session(Px421).prepare(frame, &p).is_none());
    }

    fn warm() -> Session {
        let mut s = session(Px421);
        let r = response();
        for frame in 0..30 {
            s.prepare(frame, &input(frame, 2)).unwrap();
            let v = s.finish(frame, 2, 1, &r).unwrap();
            assert!(v.forecast.is_none() && v.display.is_none());
        }
        s
    }

    #[test]
    fn first_forecast_and_lead_layout_then_reset() {
        let mut s = warm();
        let r = response();
        s.prepare(30, &input(30, 2)).unwrap();
        let v = s.finish(30, 2, 49_999_999, &r).unwrap();
        assert_eq!(v.stock.len(), 2066);
        assert_eq!(v.forecast.unwrap().curvature, 0.003);
        let scene = v.display.unwrap();
        assert_eq!(scene.lead_prob, [0.3, 0.5, 0.9]);
        assert_eq!(scene.lead[1][0], [24., 25., 26., 27.]);
        assert_eq!(scene.lead[2][5], [68., 69., 70., 71.]);
        assert!(s.finish(30, 2, 1, &r).is_none());
        s.reset();
        s.prepare(31, &input(31, 2)).unwrap();
        assert!(s.finish(31, 2, 1, &r).unwrap().forecast.is_none());
    }

    #[test]
    fn noo_synthetic_history_does_not_leak_into_live_frames() {
        let mut s = session(NooV8);
        let mut p = vec![0.; NooV8.packed_count()];
        let r = response();
        for frame in 0..36 {
            p[..SPEED].copy_from_slice(&input(frame, 2));
            s.prepare(frame, &p).unwrap();
            let v = s.finish(frame, 2, 1, &r).unwrap();
            assert_eq!(v.forecast.is_some(), frame >= 30);
        }
        p.fill(0.);
        s.prepare(36, &p).unwrap();
        assert!(!s.finish_warmup_reset(36, &r));
        s.prepare(36, &p).unwrap();
        assert!(s.finish_warmup_reset(36, &[0.; REPLY]));
        p[..SPEED].copy_from_slice(&input(37, 2));
        s.prepare(37, &p).unwrap();
        assert!(s.finish(37, 2, 1, &r).unwrap().forecast.is_none());
    }

    #[test]
    fn invalid_geometry_never_reaches_display() {
        let mut s = warm();
        for (frame, (index, x)) in
            (30..).zip([(1, 0.), (44, -1.), (48, 1.1), (59, -1.), (71, -0.1)])
        {
            let mut r = response();
            r[ACTION_END + index] = x;
            s.prepare(frame, &input(frame, 2)).unwrap();
            let v = s.finish(frame, 2, 1, &r).unwrap();
            assert!(v.display.is_none() && v.forecast.is_some());
        }
        let mut r = response();
        r[REPLY - 1] = f32::NAN;
        s.prepare(35, &input(35, 2)).unwrap();
        assert!(s.finish(35, 2, 1, &r).is_none());
    }

    #[test]
    fn late_wrong_or_ineligible_actions_never_publish() {
        let mut s = warm();
        for (frame, (mode, now, elapsed, action)) in (30..).zip([
            (2, 2, 50_000_000, [2., 0., 0., 0.]),
            (2, 1, 0, [2., 0., 0., 0.]),
            (2, 2, 0, [1., 0., 0., 0.]),
            (2, 2, 0, [2., 2.1, 0., 0.]),
            (2, 2, 0, [2., -3.51, 0., 0.]),
            (2, 2, 0, [2., 0., 0., 2.]),
            (1, 1, 0, [1., 0., 0.001, 0.]),
            (0, 2, 0, [2., 0., 0., 0.]),
        ]) {
            let mut r = response();
            r[PREFIX..ACTION_END].copy_from_slice(&action);
            s.prepare(frame, &input(frame, mode)).unwrap();
            let v = s.finish(frame, now, elapsed, &r).unwrap();
            assert!(v.forecast.is_none() && v.display.is_none());
        }
        let mut r = response();
        r[PREFIX..ACTION_END].copy_from_slice(&[1., -3.5, 0., 1.]);
        s.prepare(39, &input(39, 1)).unwrap();
        assert_eq!(s.finish(39, 1, 1, &r).unwrap().forecast.unwrap().mode, 1);
        s.prepare(42, &input(42, 1)).unwrap();
        assert!(s.finish(42, 1, 1, &r).unwrap().forecast.is_none());
        s.prepare(43, &input(43, 1)).unwrap();
        assert!(s.finish(44, 1, 1, &r).is_none());
        assert!(s.finish(43, 1, 1, &r).is_none());
    }
}
