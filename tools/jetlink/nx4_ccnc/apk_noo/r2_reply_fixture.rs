//! Private decoder checks only. Stdin contains Grid8 requests without the camera
//! planes, followed by the projected f32 bytes. No link, encoder or publisher.
#[allow(dead_code)]
#[path = "../../../../rust/crates/jetlink/src/px420_wire.rs"]
mod wire;

use std::io::{self, Read};
use wire::{Profile, ACTION_END, BASE, COMMAND, MODEL_SHA, PIXELS, PREFIX, REPLY, ROUTE, SPEC_SHA};

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [id, model, spec] = args.as_slice() else {
        panic!("expected r2 profile, model and spec");
    };
    assert!(Profile::from_id(id).is_none());
    for profile in Profile::ALL {
        let hello = [(profile.capability(), SPEC_SHA)];
        assert!(profile
            .negotiate(2, true, model, SPEC_SHA, &hello)
            .is_none());
        assert!(profile
            .negotiate(2, true, MODEL_SHA, spec, &hello)
            .is_none());
    }

    let p = Profile::NooV8R2;
    let mut decoder = p
        .negotiate(
            2,
            true,
            model,
            spec,
            &[
                (p.capability(), spec),
                (wire::R2_PLAN_KEY, wire::R2_PLAN_SHA),
            ],
        )
        .unwrap();
    let mut input = io::stdin().lock();
    let mut ticks = 0;
    let mut forecasts = 0;
    let mut scalars = vec![0u8; PIXELS * 4];
    let mut pixels = vec![0u8; 65536];
    let mut packed = vec![0.; p.packed_count()];
    for index in 0..172 {
        let mut header = [0u8; 8];
        input.read_exact(&mut header)?;
        let frame = u32::from_le_bytes(header[..4].try_into().unwrap());
        let reset = u32::from_le_bytes(header[4..].try_into().unwrap());
        assert_eq!(reset, u32::from([0, 5, 6, 13, 20, 164].contains(&index)));
        if reset == 1 {
            decoder.reset();
            ticks = 0;
        }
        ticks += 1;
        input.read_exact(&mut scalars)?;
        for (v, &bytes) in packed.iter_mut().zip(scalars.as_chunks::<4>().0) {
            *v = f32::from_le_bytes(bytes);
        }
        if packed[ROUTE..COMMAND].iter().any(|x| *x != 0.) {
            input.read_exact(&mut pixels)?;
            for (v, &bytes) in packed[PIXELS..].iter_mut().zip(pixels.as_chunks::<2>().0) {
                *v = f32::from(u16::from_le_bytes(bytes));
            }
        } else {
            packed[PIXELS..].fill(0.);
        }
        let mut bytes = [0u8; REPLY * 4];
        input.read_exact(&mut bytes)?;
        let row: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        if index == 0 {
            for (fid, bad) in [(frame, &row[..REPLY - 1]), (frame + 1, &row[..])] {
                decoder.prepare(frame, &packed).unwrap();
                assert!(decoder.finish(fid, 2, 0, bad).is_none());
            }
            let mut bad = row.clone();
            bad[REPLY - 1] = f32::NAN;
            decoder.prepare(frame, &packed).unwrap();
            assert!(decoder.finish(frame, 2, 0, &bad).is_none());
        }
        decoder.prepare(frame, &packed).unwrap();
        let mode = packed[BASE] as u8;
        let reply = decoder.finish(frame, mode, 0, &row).unwrap();
        assert_eq!(reply.stock, &row[..PREFIX]);
        let active = ticks >= 31;
        assert_eq!(reply.forecast.is_some(), active);
        assert_eq!(reply.display.is_some(), active);
        if let (Some(f), Some(s)) = (reply.forecast, reply.display) {
            forecasts += 1;
            assert_eq!(f.mode, mode);
            assert_eq!(f.acceleration, row[PREFIX + 1]);
            assert_eq!(f.curvature, row[PREFIX + 2]);
            assert_eq!(f.should_stop, row[PREFIX + 3] == 1.);
            assert_eq!(s.x, row[ACTION_END..ACTION_END + 5]);
            assert_eq!(s.lead[2][5][3], row[REPLY - 1]);
        } else {
            assert!(row[PREFIX..].iter().all(|x| *x == 0.));
        }
        assert!(decoder.finish(frame, mode, 0, &row).is_none());
    }
    assert_eq!(forecasts, 114);
    assert_eq!(input.read(&mut [0])?, 0);
    Ok(())
}
