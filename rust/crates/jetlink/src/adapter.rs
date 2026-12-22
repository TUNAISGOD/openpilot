use crate::{contract, px420_wire as px, Deadline, Error};
use openpilot_modeld::{parse::RawOutputs, prediction::DrivingPrediction};
use std::collections::BTreeMap;

pub struct Adapter {
    parallax: bool,
    noo: Option<NooInput>,
    pub(crate) scene: Option<px::Scene>,
    requested_mode: u8,
    pub(crate) policy: Option<crate::parallax::Action>,
    audit_start: Option<usize>,
    pub(crate) lane_audit: Option<[f32; 7]>,
    previous_desire: [f32; 8],
    reset_next: bool,
    slices: BTreeMap<String, [usize; 2]>,
    output_count: usize,
    plan: [usize; 2],
    hidden: Option<[usize; 2]>,
    previous_features: Vec<f32>,
    /// A navigation graph (N16): `navigation` follows the 12 scalars.
    navigation: bool,
    /// The extra inputs' floats (`behavior_cond`), the last of every frame.
    extra: Vec<f32>,
}
/// The validated route and stock prefix always travel with the same
/// inference. The command is meaningless without a matching fresh map.
#[derive(Default)]
struct NooInput {
    route_id: u64,
    rendered_ns: u64,
    stock: Vec<f32>,
}

impl NooInput {
    fn live(rendered_ns: u64, now_ns: u64) -> bool {
        rendered_ns != 0
            && now_ns
                .checked_sub(rendered_ns)
                .is_some_and(|age| age < 500_000_000)
    }

    fn pack(
        &mut self,
        packed: &mut [f32],
        speed: f32,
        (route_id, changed_ns): (u64, u64),
        command: &[f32; 47],
        map: Option<openpilot_mapsd::output::Map>,
        now_ns: u64,
    ) {
        self.route_id = 0;
        self.rendered_ns = 0;
        self.stock.clear();
        if !speed.is_finite() || speed < 0. {
            packed[px::SPEED..].fill(0.);
            return;
        }
        packed[px::SPEED] = speed;
        let Some(map) = map.filter(|map| {
            route_id != 0
                && map.valid
                && route_id == map.route_id
                && changed_ns != 0
                && map.rendered_ns >= changed_ns
                && Self::live(map.rendered_ns, now_ns)
                && map.image.len() == openpilot_mapsd::output::MAP_BYTES
                && map.image.iter().any(|v| *v != 0)
                && command.iter().all(|x| x.is_finite())
        }) else {
            packed[px::ROUTE..].fill(0.);
            return;
        };
        self.route_id = route_id;
        self.rendered_ns = map.rendered_ns;
        for (dest, shift) in packed[px::ROUTE..px::COMMAND]
            .iter_mut()
            .zip([48, 32, 16, 0])
        {
            *dest = f32::from((route_id >> shift) as u16);
        }
        packed[px::COMMAND..px::PIXELS].copy_from_slice(command);
        for (dest, pair) in packed[px::PIXELS..]
            .iter_mut()
            .zip(map.image.as_chunks::<2>().0)
        {
            *dest = f32::from(u16::from_le_bytes(*pair));
        }
    }
}

impl Adapter {
    pub(crate) fn for_session(
        session: &crate::session_contract::SessionContract,
    ) -> Result<Self, Error> {
        let mut adapter = Self::for_spec(&session.spec)?;
        if session.grid8.is_some_and(px::Profile::noo) {
            adapter.noo = Some(NooInput::default());
        }
        Ok(adapter)
    }

    pub(crate) fn set_noo(
        &mut self,
        packed: &mut [f32],
        speed: f32,
        route: (u64, u64),
        command: &[f32; 47],
        map: Option<openpilot_mapsd::output::Map>,
    ) {
        if let Some(noo) = &mut self.noo {
            noo.pack(packed, speed, route, command, map, crate::now_ns());
        }
    }

    pub(crate) fn noo_row(&self) -> Option<(&[f32], u64, u64)> {
        let noo = self.noo.as_ref()?;
        let route = if NooInput::live(noo.rendered_ns, crate::now_ns()) {
            noo.route_id
        } else {
            0
        };
        (noo.stock.len() == px::PREFIX).then_some((&noo.stock, route, noo.rendered_ns))
    }

    pub fn new() -> Result<Self, Error> {
        Self::for_spec(&crate::model_spec::ModelSpec::parse(
            contract::CONTRACT_JSON.as_bytes(),
        )?)
    }
    pub fn for_spec(spec: &crate::model_spec::ModelSpec) -> Result<Self, Error> {
        spec.validate()?;
        let mut slices: BTreeMap<String, [usize; 2]> = spec
            .output_slices
            .keys()
            .map(|name| Ok((name.clone(), spec.range(name)?)))
            .collect::<Result<_, Error>>()?;
        let parallax = px::grid8_model(&spec.sha256);
        if parallax {
            if !crate::jetson_pick::supports_v2(spec) {
                return Err(Error::Contract("Parallax graph mismatch"));
            }
            // Those outputs belong to the host. Never present the four
            // policy values to the base model parser as hidden state.
            if spec.sha256 == crate::jetson_pick::R2_SHA {
                slices.retain(|_, bounds| bounds[1] <= px::PREFIX);
            } else {
                slices.remove("hidden_state");
                slices.remove("pad");
            }
        }
        // LS2's extra logits have no verified mapping to local signal/stop or
        // lane control. Preserve the full wire shape and both navigation inputs.
        if spec.sha256 == crate::jetson_pick::LS2_SHA {
            slices.remove("noo_aux");
        }
        // T6w5's auxiliary values stay on the wire until their control
        // semantics have been verified against the local NOO filter.
        let audit_start = if spec.sha256 == crate::jetson_pick::T6W5_SHA {
            slices
                .remove("noo_aux")
                .filter(|[a, b]| b.checked_sub(*a) == Some(17))
                .map(|[a, _]| a + 10)
        } else {
            None
        };
        // Original get_action consumes action[0,0:2]; retain all raw values on the wire.
        if let Some(section) = slices.get_mut("action") {
            section[1] = section[0] + 2;
        }
        Ok(Self {
            parallax,
            noo: None,
            scene: None,
            requested_mode: 0,
            policy: None,
            audit_start,
            lane_audit: None,
            hidden: if spec.stateful() {
                None
            } else {
                Some(spec.range("hidden_state")?)
            },
            previous_features: if spec.stateful() {
                Vec::new()
            } else {
                vec![0.; spec.range("hidden_state")?[1] - spec.range("hidden_state")?[0]]
            },
            previous_desire: [0.0; 8],
            navigation: !parallax && spec.navigation(),
            extra: spec.extra_floats()?,
            reset_next: true,
            plan: slices["plan"],
            slices,
            output_count: spec.reply_count()?,
        })
    }
    pub fn reset(&mut self) {
        self.policy = None;
        self.scene = None;
        if let Some(noo) = &mut self.noo {
            noo.stock.clear();
            noo.route_id = 0;
            noo.rendered_ns = 0;
        }
        self.requested_mode = 0;
        self.lane_audit = None;
        self.previous_desire.fill(0.0);
        self.previous_features.fill(0.0);
        self.reset_next = true;
    }
    pub fn reset_next(&self) -> bool {
        self.reset_next
    }
    pub fn prepare(
        &mut self,
        warped: &[u8],
        mut desire: [f32; 8],
        traffic: [f32; 2],
        action: [f32; 2],
        prepare_only: bool,
    ) -> Result<Option<[f32; 12]>, Error> {
        if prepare_only {
            self.reset();
            return Ok(None);
        }
        if warped.len() != contract::WARPED_BYTES {
            return Err(Error::Contract("warped camera shape"));
        }
        desire[0] = 0.0;
        let mut packed = [0.0; 12];
        for i in 0..8 {
            if !desire[i].is_finite() {
                return Err(Error::Contract("nonfinite desire"));
            }
            packed[i] = if desire[i] - self.previous_desire[i] > 0.99 {
                desire[i]
            } else {
                0.0
            };
        }
        packed[8..10].copy_from_slice(&traffic);
        packed[10..12].copy_from_slice(&action);
        contract::check_input(warped, &packed)?;
        // Only accepted inputs consume a rising desire pulse.
        self.previous_desire = desire;
        Ok(Some(packed))
    }
    pub fn prepare_session(
        &mut self,
        warped: &[u8],
        desire: [f32; 8],
        traffic: [f32; 2],
        action: [f32; 2],
        navigation: &[f32; crate::model_spec::NAVIGATION_FLOATS],
        packed_count: usize,
    ) -> Result<Vec<f32>, Error> {
        let extended = if self.navigation {
            crate::model_spec::NAVIGATION_FLOATS
        } else {
            self.previous_features.len()
        };
        let scalars = 12
            + self.extra.len()
            + if self.noo.is_some() {
                px::Profile::NooV8.packed_count() - px::BASE
            } else if self.parallax {
                crate::parallax::MOTION
            } else {
                0
            };
        // Only a graph without navigation can send the scalars alone.
        if packed_count != scalars + extended && (self.navigation || packed_count != scalars) {
            return Err(Error::Contract("session recurrent packed size"));
        }
        if self.navigation && !navigation.iter().all(|v| v.is_finite()) {
            return Err(Error::Contract("navigation input finite"));
        }
        let controls = self
            .prepare(warped, desire, traffic, action, false)?
            .ok_or(Error::Contract("prepared controls missing"))?;
        let mut packed = Vec::with_capacity(packed_count);
        packed.extend_from_slice(&controls);
        if packed_count > scalars {
            if self.navigation {
                packed.extend_from_slice(navigation);
            } else {
                packed.extend_from_slice(&self.previous_features);
            }
        }
        packed.extend_from_slice(&self.extra);
        if self.parallax {
            self.requested_mode = 0;
            if let Some(noo) = &mut self.noo {
                // A camera gap skips set_noo. Never attribute its blank
                // packet to the previous frame's navigation command.
                noo.route_id = 0;
                noo.rendered_ns = 0;
                noo.stock.clear();
            }
            // An all-zero motion area explicitly resets the peer history.
            packed.resize(packed_count, 0.);
        }
        Ok(packed)
    }
    pub(crate) fn set_sample(
        &mut self,
        frame: u32,
        packed: &mut [f32],
        sample: Option<crate::parallax::Sample>,
    ) {
        self.requested_mode = sample
            .and_then(|s| s.pack(frame, packed.get_mut(px::BASE..px::SPEED)?))
            .unwrap_or(0);
    }
    pub fn parse(
        &mut self,
        output: &[f32],
        deadline: Deadline,
    ) -> Result<DrivingPrediction, Error> {
        self.lane_audit = None;
        self.policy = None;
        self.scene = None;
        if let Some(noo) = &mut self.noo {
            noo.stock.clear();
        }
        let mode = std::mem::take(&mut self.requested_mode);
        deadline.remaining()?;
        if output.len() != self.output_count || !output.iter().all(|v| v.is_finite()) {
            return Err(Error::Contract("selected model output shape/finite"));
        }
        let mut plan = self.plan;
        if plan[1] - plan[0] == 4955 {
            let winner = crate::plan_hypothesis::winner(std::array::from_fn(|i| {
                output[plan[0] + i * 991 + 990]
            }));
            plan[0] += winner * 991;
            plan[1] = plan[0] + 990;
        }
        *self.slices.get_mut("plan").expect("validated plan") = plan;
        let base = if self.parallax {
            &output[..crate::parallax::PREFIX]
        } else {
            output
        };
        let parsed = DrivingPrediction::parse(&RawOutputs::new(base, &self.slices)?)?;
        if let Some([start, stop]) = self.hidden {
            self.previous_features.copy_from_slice(&output[start..stop]);
        }
        self.reset_next = false;
        deadline.remaining()?;
        if self.parallax {
            self.policy = crate::parallax::Action::decode(mode, output);
            if self.policy.is_some() {
                self.scene = px::Scene::decode(&output[px::ACTION_END..]);
            }
            if let Some(noo) = &mut self.noo {
                noo.stock.extend_from_slice(base);
            }
        }
        // Keep these logits out of DrivingPrediction, even for accepted frames.
        self.lane_audit = self
            .audit_start
            .and_then(|i| output.get(i..i + 7)?.try_into().ok());
        Ok(parsed)
    }
}

#[cfg(test)]
mod n16_tests {
    use super::*;

    #[test]
    fn grid8_map_requires_a_fresh_nonblank_render_of_the_requested_route() {
        use openpilot_mapsd::output::{Map, MAP_BYTES};
        let mut packed = vec![0.; px::Profile::NooV8.packed_count()];
        let mut input = NooInput::default();
        let route = 0x1234_5678_abcd_ef01;
        let now = 1_000_000_000;
        let mut command = [0.; 47];
        command[10] = 1.;
        command[46] = 0.25;
        let mut map = Map {
            route_id: route,
            valid: true,
            rendered_ns: now - 499_999_999,
            image: vec![0; MAP_BYTES],
        };
        map.image[..2].copy_from_slice(&[0xcd, 0xab]);
        map.image[MAP_BYTES - 1] = 0xff;
        let current = (route, map.rendered_ns);
        input.pack(&mut packed, 12., current, &command, Some(map.clone()), now);
        assert_eq!(input.route_id, route);
        assert_eq!(
            &packed[px::ROUTE..px::COMMAND],
            &[4660., 22136., 43981., 61185.]
        );
        assert_eq!(&packed[px::COMMAND..px::PIXELS], &command);
        assert_eq!(packed[px::PIXELS], 43981.);
        assert_eq!(*packed.last().unwrap(), 65280.);
        // A new source can publish exactly the same geometry as the old one.
        input.pack(
            &mut packed,
            12.,
            (route, map.rendered_ns + 1),
            &command,
            Some(map.clone()),
            now,
        );
        assert_eq!((input.route_id, input.rendered_ns), (0, 0));
        assert!(packed[px::ROUTE..].iter().all(|x| *x == 0.));
        for bad in [
            None,
            Some(Map {
                route_id: route + 1,
                ..map.clone()
            }),
            Some(Map {
                route_id: 0,
                ..map.clone()
            }),
            Some(Map {
                rendered_ns: now - 500_000_000,
                ..map.clone()
            }),
            Some(Map {
                rendered_ns: now + 1,
                ..map.clone()
            }),
            Some(Map {
                valid: false,
                ..map.clone()
            }),
            Some(Map {
                image: vec![0; MAP_BYTES],
                ..map.clone()
            }),
            Some(Map {
                image: vec![1; MAP_BYTES - 1],
                ..map.clone()
            }),
        ] {
            packed[px::SPEED..].fill(1.);
            input.pack(&mut packed, 6., current, &command, bad, now);
            assert_eq!(input.route_id, 0);
            assert_eq!(packed[px::SPEED], 6.);
            assert!(packed[px::ROUTE..].iter().all(|x| *x == 0.));
        }
        input.pack(
            &mut packed,
            f32::NAN,
            current,
            &command,
            Some(map.clone()),
            now,
        );
        assert!(packed[px::SPEED..].iter().all(|x| *x == 0.));
        command[0] = f32::NAN;
        input.pack(&mut packed, 1., current, &command, Some(map), now);
        assert!(packed[px::ROUTE..].iter().all(|x| *x == 0.));
    }

    #[test]
    fn springbok_sends_no_navigation_and_reads_the_entire_graph() {
        let spec = crate::jetson_pick::springbok_spec().unwrap();
        let mut adapter = Adapter::for_spec(&spec).unwrap();
        let warped = vec![0; contract::WARPED_BYTES];
        let pack = |a: &mut Adapter, nav, size| {
            a.prepare_session(
                &warped,
                [0.; 8],
                [1., 0.],
                [0.2, 0.],
                &[nav; crate::model_spec::NAVIGATION_FLOATS],
                size,
            )
        };
        let first = pack(&mut adapter, 0., 12).unwrap();
        assert_eq!(first.len(), 12);
        adapter.reset();
        assert_eq!(pack(&mut adapter, 1., 12).unwrap(), first);
        assert!(pack(&mut adapter, 1., 59).is_err());
        let output = vec![0.01; spec.output_count().unwrap()];
        let deadline = Deadline::after(std::time::Duration::from_secs(1)).unwrap();
        assert!(adapter.parse(&output, deadline).unwrap().noo_aux.is_none());
        assert!(adapter.lane_audit.is_none());
        assert!(adapter.parse(&output[..2066], deadline).is_err());
    }

    #[test]
    fn t6w5_keeps_full_output_size_without_consuming_the_auxiliary_head() {
        let spec = crate::jetson_pick::t6w5_spec().unwrap();
        let mut adapter = Adapter::for_spec(&spec).unwrap();
        let mut output = vec![0.01; spec.output_count().unwrap()];
        let [start, end] = spec.range("noo_aux").unwrap();
        output[start..end].fill(1.);
        let deadline = Deadline::after(std::time::Duration::from_secs(1)).unwrap();
        assert!(adapter.parse(&output[..start], deadline).is_err());
        assert_eq!(adapter.parse(&output, deadline).unwrap().noo_aux, None);

        assert_eq!(adapter.lane_audit, Some([1.; 7]));
        output[start + 9] = 9.;
        output[start + 10] = -2.;
        output[end - 1] = 5.;
        assert!(adapter.parse(&output, deadline).unwrap().noo_aux.is_none());
        assert_eq!(adapter.lane_audit, Some([-2., 1., 1., 1., 1., 1., 5.]));
        output[end - 1] = f32::NAN;
        assert!(adapter.parse(&output, deadline).is_err());
        assert_eq!(adapter.lane_audit, None);
        output[start..end].fill(1.);
        let mut other = spec;
        other.sha256 = "a".repeat(64);
        let mut adapter = Adapter::for_spec(&other).unwrap();
        assert_eq!(
            adapter.parse(&output, deadline).unwrap().noo_aux,
            Some([1.; 17])
        );
        assert_eq!(adapter.lane_audit, None);
    }

    #[test]
    fn rejected_frames_leave_the_next_desire_pulse_intact() {
        let mut adapter = Adapter::new().unwrap();
        let warped = vec![0; contract::WARPED_BYTES];
        let mut pack = |desire, action| adapter.prepare(&warped, desire, [1., 0.], action, false);
        let mut left = [0.; 8];
        left[3] = 1.;
        assert!(pack(left, [f32::NAN, 0.]).is_err());
        let mut invalid = left;
        invalid[3] = f32::NAN;
        assert!(pack(invalid, [0.; 2]).is_err());
        let first = pack(left, [0.; 2]).unwrap().unwrap();
        let next = pack(left, [0.; 2]).unwrap().unwrap();
        assert_eq!((first[3], next[3]), (1., 0.));
    }

    #[test]
    fn n16_rejects_a_missing_navigation_vector_before_updating_desire() {
        let spec = crate::model_spec::ModelSpec::parse(include_bytes!("../data/n16.json")).unwrap();
        let mut adapter = Adapter::for_spec(&spec).unwrap();
        let warped = vec![0; contract::WARPED_BYTES];
        let nav = [0.; crate::model_spec::NAVIGATION_FLOATS];
        let mut right = [0.; 8];
        right[4] = 1.;
        let mut pack = |n| adapter.prepare_session(&warped, right, [1., 0.], [0.; 2], &nav, n);
        assert!(pack(12).is_err());
        let full = pack(12 + nav.len()).unwrap();
        assert_eq!(full[4], 1.);
    }

    #[test]
    fn n16_outputs_parse_and_navigation_rides_after_the_scalars() {
        let spec = crate::model_spec::ModelSpec::parse(include_bytes!("../data/n16.json")).unwrap();
        let mut adapter = Adapter::for_spec(&spec).unwrap();
        let warped = vec![0u8; contract::WARPED_BYTES];
        let mut navigation = [0f32; crate::model_spec::NAVIGATION_FLOATS];
        navigation[15] = 1.;
        navigation[46] = 2.5;
        let packed = adapter
            .prepare_session(
                &warped,
                [0.; 8],
                [1., 0.],
                [0.2, 0.],
                &navigation,
                12 + crate::model_spec::NAVIGATION_FLOATS,
            )
            .unwrap();
        assert_eq!(packed.len(), 59);
        assert_eq!(&packed[12..], &navigation);
        let output = vec![0.01f32; spec.output_count().unwrap()];
        let deadline = crate::Deadline(crate::now_ns() + 1_000_000_000);
        adapter.parse(&output, deadline).expect("N16 output parses");
    }

    #[test]
    fn an_extra_input_ends_every_frame_after_navigation() {
        let mut spec = crate::model_spec::ModelSpec::parse(include_bytes!(
            "../data/behavior_conditioning.json"
        ))
        .unwrap();
        let warped = vec![0u8; contract::WARPED_BYTES];
        let navigation = [2.5f32; crate::model_spec::NAVIGATION_FLOATS];
        let pack = |spec: &crate::model_spec::ModelSpec, count| {
            Adapter::for_spec(spec).unwrap().prepare_session(
                &warped,
                [0.; 8],
                [1., 0.],
                [0.2, 0.3],
                &navigation,
                count,
            )
        };
        let packed = pack(&spec, 13).unwrap();
        assert_eq!(
            packed,
            [0., 0., 0., 0., 0., 0., 0., 0., 1., 0., 0.2, 0.3, 1.]
        );
        assert!(pack(&spec, 12).is_err());
        spec.input_shapes
            .insert("nav_map".into(), vec![1, 1, 256, 256]);
        spec.input_shapes.insert("navigation".into(), vec![1, 47]);
        let packed = pack(&spec, 60).unwrap();
        assert_eq!(&packed[12..59], &navigation);
        assert_eq!(packed[59], 1.);
        assert!(pack(&spec, 59).is_err());
    }
}
