//! Generate unpadded INFER_REQ bodies for test_replay.py using the actual Rust codec.
//! Standalone only. This is deliberately outside the vehicle's profile registry.
#[allow(dead_code)]
#[path = "../../../../rust/crates/jetlink/src/px420_wire.rs"]
mod wire;

use std::io::{self, Write};
use wire::{Profile, BASE, COMMAND, MODEL_SHA, PIXELS, ROUTE, SPEC_SHA, SPEED};

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [new_id, model, spec] = args.as_slice() else {
        panic!("expected replay profile, ONNX digest and spec digest");
    };
    // A caller must not be able to present the APK graph under a live policy.
    assert!(Profile::from_id(new_id).is_none());
    for profile in Profile::ALL {
        let hello = [(profile.capability(), SPEC_SHA)];
        assert!(profile
            .negotiate(2, true, model, SPEC_SHA, &hello)
            .is_none());
        assert!(profile
            .negotiate(2, true, MODEL_SHA, spec, &hello)
            .is_none());
    }
    let profile = Profile::NooV8;
    let mut session = profile
        .negotiate(
            2,
            true,
            MODEL_SHA,
            SPEC_SHA,
            &[(profile.capability(), SPEC_SHA)],
        )
        .unwrap();
    let mut stdout = io::stdout().lock();
    for (frame, route, command) in [
        (1u32, 0u64, 0usize),
        (2, 0x1234_5678_9abc_def0, 10),
        (3, 0x1234_5678_9abc_def0, 10),
        (4, 0x1234_5678_9abc_def1, 15),
        (5, 0, 0),
        (6, 0, 0),
    ] {
        let reset = frame == 1 || frame == 6;
        if reset {
            session.reset();
        }
        let mut p = vec![0.; profile.packed_count()];
        p[3] = f32::from(frame == 2);
        p[8..12].copy_from_slice(&[1., 0., 0.48, 0.375]);
        let eof = 1_000_000_000 + u64::from(frame) * 50_000_000;
        let m = &mut p[BASE..SPEED];
        m[0..6].copy_from_slice(&[2., 10., 0.001, 13., 0., frame as f32]);
        for (v, shift) in m[6..10].iter_mut().zip([48, 32, 16, 0]) {
            *v = f32::from((eof >> shift) as u16);
        }
        m[10] = 1.;
        m[11] = 0xabcd as f32;
        m[6411] = 0.75;
        m[8459] = 1.;
        p[SPEED] = 10.;
        if route != 0 {
            for (v, shift) in p[ROUTE..COMMAND].iter_mut().zip([48, 32, 16, 0]) {
                *v = f32::from((route >> shift) as u16);
            }
            p[COMMAND + command] = 1.;
            p[COMMAND + 46] = 0.2;
            p[PIXELS] = 0xef01 as f32;
            p[PIXELS + 32767] = 0x7fab as f32;
        }
        let mut body = Vec::new();
        body.extend(frame.to_le_bytes());
        body.extend(u32::from(reset).to_le_bytes());
        body.extend((0..2 * 6 * 128 * 256).map(|i| (i % 256) as u8));
        session.prepare(frame, &p).unwrap().append_to(&mut body);
        stdout.write_all(&(body.len() as u32).to_le_bytes())?;
        stdout.write_all(&body)?;
        if frame == 6 {
            assert!(session.finish(frame, 0, 0, &[0.; 22240]).is_none());
        } else {
            assert!(session.finish(frame, 0, 0, &[0.; wire::REPLY]).is_some());
        }
    }
    Ok(())
}
