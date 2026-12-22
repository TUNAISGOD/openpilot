//! Private, non-publishing r2 acceptance probe. No CAN, CarControl or production RPC.
//! The same readout and modelV2 serialization run offline and in the isolated USB session.
#[path = "r2_parked/guardian.rs"]
mod guardian;

use capnp::message::Builder;
use openpilot_cereal::log_capnp::event;
use openpilot_driving_modeld::{
    jetlink::{policy_session, publication, Policy},
    noo_v8::{Frame, Readout},
    parallax::Request,
    publication::Messages,
};
use openpilot_jetlink::{
    contract::WARPED_BYTES,
    parallax::Action,
    px420_wire::{self as wire, Profile::NooV8R2 as R2},
    rpc::{decode_floats, encode_generation, ProxyClient},
    runtime::Status,
    transition::{Decision, Phase, Source},
    Deadline,
};
use openpilot_messaging::parallax::{NooValidity, Session};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};

const FIXTURE: &str = "494ed551f22a5a2c818a73e47dcd9a19af34bb616b46ac1eed4d5cd980af45c1";
const PERIOD: Duration = Duration::from_millis(50);
type Check<T> = Result<T, Box<dyn std::error::Error>>;

fn limbs(values: &[f32]) -> u64 {
    values.iter().fold(0, |n, &x| (n << 16) | x as u64)
}

fn messages(id: u32) -> Messages {
    let mut model = Builder::new_default();
    let mut root = model.init_root::<event::Builder>();
    root.set_valid(true);
    root.init_model_v2().set_frame_id(id);
    let mut driving = Builder::new_default();
    let mut root = driving.init_root::<event::Builder>();
    root.set_valid(true);
    root.init_driving_model_data().set_frame_id(id);
    let mut pose = Builder::new_default();
    pose.init_root::<event::Builder>().init_camera_odometry();
    Messages {
        model,
        driving,
        pose,
    }
}

#[derive(Default)]
struct Steering {
    readout: Readout,
    base: usize,
    steering: usize,
    digest: Sha256,
}

impl Steering {
    fn check(
        &mut self,
        frame: u32,
        packed: &[f32],
        row: &[f32],
        generation: [u8; 16],
        ms: f64,
    ) -> Check<()> {
        let m = &packed[wire::BASE..wire::SPEED];
        let route = limbs(&packed[wire::ROUTE..wire::COMMAND]);
        let connection = u64::from_le_bytes(generation[..8].try_into()?);
        let session = policy_session(R2.model(), Some(R2), Some((R2, connection)))
            .ok_or("missing session")?;
        let tail = &row[wire::PREFIX..];
        let px = (tail[0] == 2.).then(|| Action {
            mode: 2,
            acceleration: tail[1],
            curvature: tail[2],
            should_stop: tail[3] == 1.,
        });
        let noo = self.readout.update((route != 0).then_some(Frame {
            connection,
            frame,
            eof: limbs(&m[6..10]),
            speed: m[1],
            curvature: m[2],
            route,
            command: packed[wire::COMMAND..wire::PIXELS].try_into()?,
            row: &row[..wire::PREFIX],
            steering: px.map(|p| p.curvature),
        }));
        let mut output = messages(frame);
        let expected = (noo.base, noo.steering);
        let policy = Policy {
            session,
            request: Request {
                mode: m[0] as u8,
                section: 0,
                connection,
            },
            validity: (route != 0).then_some(NooValidity {
                key: route,
                expires_ns: limbs(&m[6..10]) + 50_000_000,
            }),
            noo,
            scene: None,
        };
        let status = Status {
            decision: Decision {
                source: Source::Jetlink,
                phase: Phase::Active,
                loss_latched: false,
                reset_required: false,
            },
            generation: encode_generation(generation),
            handoff_mono_time: 0,
            delay_mono_time: 0,
            frame,
            execution_ms: ms,
            validated: true,
            link_warning: None,
            lane_audit: None,
            parallax: px,
        };
        publication(&mut output, &status, true, None, false, Some(policy))?;
        let bytes = capnp::serialize::write_message_to_words(&output.model);
        let reader =
            capnp::serialize::read_message_from_flat_slice(&mut &bytes[..], Default::default())?;
        let event::ModelV2(Ok(model)) = reader.get_root::<event::Reader>()?.which()? else {
            return Err("missing modelV2".into());
        };
        let action = model.get_action()?;
        let actual = (
            action.get_noo_active().then(|| action.get_noo_curvature()),
            action
                .get_noo_steering_active()
                .then(|| action.get_noo_steering_curvature()),
        );
        if Session::read(model) != Some(session)
            || actual != expected
            || action.get_desired_curvature() != 0.
        {
            return Err("drivingd steering gate or serialization mismatch".into());
        }
        self.base += usize::from(actual.0.is_some());
        self.steering += usize::from(actual.1.is_some());
        for value in [actual.0, actual.1] {
            self.digest.update([u8::from(value.is_some())]);
            self.digest.update(value.unwrap_or_default().to_le_bytes());
        }
        Ok(())
    }
}

struct Sample {
    frame: u32,
    mono_ns: u64,
    rtt: Duration,
    total: Duration,
}

#[derive(Default)]
struct Latency {
    generation: Option<String>,
    samples: Vec<Sample>,
}

fn distribution(mut times: Vec<Duration>) -> String {
    times.sort_unstable();
    let n = times.len();
    let us = |p: usize| times[(p * n).div_ceil(100).max(1) - 1].as_nanos() as f64 / 1000.;
    format!(
        "n={n} us min={:.3} p50={:.3} p95={:.3} p99={:.3} max={:.3}",
        us(0),
        us(50),
        us(95),
        us(99),
        us(100)
    )
}

impl Latency {
    fn push(&mut self, sample: Sample) -> Check<()> {
        let total = sample.total;
        self.samples.push(sample);
        if self.generation.is_some() && total >= PERIOD {
            return Err(format!("deadline at sample {}: {total:?}", self.samples.len() - 1).into());
        }
        Ok(())
    }

    fn report(&self, out: Option<fs::File>) -> Check<()> {
        if self.samples.is_empty() {
            return Ok(());
        }
        let label = if self.generation.is_some() {
            "USB+IPC"
        } else {
            "offline-decode"
        };
        println!(
            "{label} {}",
            distribution(self.samples.iter().map(|s| s.rtt).collect())
        );
        println!(
            "{label}+drivingd {}",
            distribution(self.samples.iter().map(|s| s.total).collect())
        );
        let Some(mut out) = out else { return Ok(()) };
        let wire = self
            .generation
            .as_ref()
            .map(|generation| {
                fs::read_to_string(
                    Path::new(openpilot_jetlink::park::r2::ROOT)
                        .join(format!("peer-{generation}.jsonl")),
                )
            })
            .transpose()?;
        let mut lines = wire.as_deref().unwrap_or_default().lines();
        for (i, s) in self.samples.iter().enumerate() {
            let peer = lines
                .next()
                .map(serde_json::from_str::<serde_json::Value>)
                .transpose()?;
            if wire.is_some() && peer.as_ref().is_none_or(|p| p["frame"] != s.frame) {
                return Err("missing or mismatched per-frame Jetson timing".into());
            }
            writeln!(
                out,
                "{}",
                serde_json::json!({
                    "sample":i, "frame":s.frame, "mono_ns":s.mono_ns, "source":label,
                    "generation":self.generation, "rtt_ns":s.rtt.as_nanos(),
                    "with_drivingd_ns":s.total.as_nanos(), "peer":peer
                })
            )?;
        }
        if lines.next().is_some() {
            return Err("unexpected extra Jetson timing".into());
        }
        Ok(())
    }
}

fn replay(
    mut input: &[u8],
    mut peer: Option<&mut ProxyClient>,
    latency: &mut Latency,
) -> Check<()> {
    latency.generation = peer.as_ref().map(|p| encode_generation(p.generation));
    let generation = peer.as_ref().map_or([1; 16], |p| p.generation);
    let mut steering = Steering::default();
    let mut forecasts = 0;
    let mut decoder = R2
        .negotiate(
            2,
            true,
            R2.model(),
            R2.spec_sha(),
            &[
                (R2.capability(), R2.spec_sha()),
                (wire::R2_PLAN_KEY, wire::R2_PLAN_SHA),
            ],
        )
        .ok_or("contract")?;
    for i in 0..172 {
        let mut len = [0; 4];
        input.read_exact(&mut len)?;
        let mut body = vec![0; u32::from_le_bytes(len) as usize];
        input.read_exact(&mut body)?;
        let frame = u32::from_le_bytes(body[..4].try_into()?);
        let reset = u32::from_le_bytes(body[4..8].try_into()?) == 1;
        if reset {
            decoder.reset();
            steering.readout.update(None);
        }
        let image = &body[8..8 + WARPED_BYTES];
        let (head, map) = body[8 + WARPED_BYTES..].split_at(wire::PIXELS * 4);
        let mut packed = decode_floats(head)?;
        packed.extend(
            map.as_chunks::<2>()
                .0
                .iter()
                .map(|&b| f32::from(u16::from_le_bytes(b))),
        );
        packed.resize(R2.packed_count(), 0.);
        decoder.prepare(frame, &packed).ok_or("request contract")?;
        let mut expected = [0; wire::REPLY * 4];
        input.read_exact(&mut expected)?;
        let live = peer.is_some();
        if live {
            guardian::require_park()?;
        }
        let mono_ns = openpilot_jetlink::now_ns();
        let start = Instant::now();
        let row = if let Some(p) = peer.as_deref_mut() {
            p.infer(frame, image, &packed, Deadline::after(PERIOD)?, reset)?
        } else {
            decode_floats(&expected)?
        };
        let rtt = start.elapsed();
        if row.len() != wire::REPLY || !row.iter().flat_map(|v| v.to_le_bytes()).eq(expected) {
            return Err(format!("Orin reply mismatch at sample {i}").into());
        }
        let decoded = decoder
            .finish(frame, packed[wire::BASE] as u8, rtt.as_nanos() as u64, &row)
            .ok_or("reply contract")?;
        forecasts += usize::from(decoded.forecast.is_some());
        steering.check(
            frame,
            &packed,
            &row,
            generation,
            if live { rtt.as_secs_f64() * 1000. } else { 1. },
        )?;
        latency.push(Sample {
            frame,
            mono_ns,
            rtt,
            total: start.elapsed(),
        })?;
        if live {
            guardian::require_park()?;
            std::thread::sleep(PERIOD.saturating_sub(start.elapsed()));
        }
    }
    let digest = format!("{:x}", steering.digest.finalize());
    println!(
        "frames=172 forecasts={forecasts} base={} steering={} action_sha256={digest}",
        steering.base, steering.steering
    );
    if !input.is_empty()
        || forecasts != 114
        || steering.base != 47
        || steering.steering != 44
        || digest != "3f2eeca6c10a4c2eb62a591a0cca9b6563342601fcabec9330a774e53f1368d1"
    {
        return Err("incomplete drivingd coverage".into());
    }
    Ok(())
}

fn main() -> Check<()> {
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    let path_out = if args.len() == 4 && args[2] == "--latency-out" {
        let out = args.pop();
        args.pop();
        out
    } else {
        None
    };
    match args.as_slice() {
        [mode, path] if matches!(mode.as_str(), "--offline" | "--parked-usb") => {
            let data = fs::read(path)?;
            if format!("{:x}", Sha256::digest(&data)) != FIXTURE {
                return Err("unverified fixture".into());
            }
            let out = path_out.map(|path| fs::OpenOptions::new().write(true).create_new(true)
                .mode(0o600).open(path)).transpose()?;
            let mut latency = Latency::default();
            let result = if mode == "--offline" {
                replay(&data, None, &mut latency)
            } else {
                guardian::run(&data, &mut latency)
            };
            let report = latency.report(out);
            result.and(report)
        }
        [mode, id] if mode == "--stage-private" && path_out.is_none() => guardian::stage(id),
        [mode] if mode == "--check-park" => guardian::wait_park(),
        _ => Err("usage: r2_parked --check-park | --stage-private BASELINE | (--offline|--parked-usb) parked.bin [--latency-out FILE.jsonl]".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_for_each_of_172_frames() {
        let values = (1..=172).rev().map(Duration::from_micros).collect();
        assert_eq!(
            distribution(values),
            "n=172 us min=1.000 p50=86.000 p95=164.000 p99=171.000 max=172.000"
        );
    }

    #[test]
    fn exact_deadline_is_already_a_failure() {
        let mut latency = Latency {
            generation: Some("test".into()),
            ..Default::default()
        };
        for total in [
            PERIOD - Duration::from_nanos(1),
            PERIOD,
            PERIOD + Duration::from_nanos(1),
        ] {
            assert_eq!(
                latency
                    .push(Sample {
                        frame: 1,
                        mono_ns: 0,
                        rtt: Duration::from_millis(25),
                        total
                    })
                    .is_ok(),
                total < PERIOD
            );
        }
    }
}
