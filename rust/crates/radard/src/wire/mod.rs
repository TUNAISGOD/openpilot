mod decode;
mod publication;
use crate::{controller::Options, math::maximum, Error};
use capnp::{message::ReaderOptions, serialize};
pub use decode::{display_points, model, points, yaw};
use openpilot_cereal::car_capnp::car_params;
pub use publication::publication;

pub fn group1_enabled(bytes: &[u8], radar_mode: i32) -> Result<bool, Error> {
    let message = serialize::read_message(bytes, ReaderOptions::new())?;
    let cp = message.get_root::<car_params::Reader<'_>>()?;
    Ok(crate::controller::group1::eligible(
        cp.get_brand()?.to_str()?,
        cp.get_car_fingerprint()?.to_str()?,
        cp.get_flags(),
        cp.get_ext_flags(),
        radar_mode,
    ))
}

pub fn configuration(bytes: &[u8], radar_mode: i32, corner_mode: i32) -> Result<Options, Error> {
    let message = serialize::read_message(bytes, ReaderOptions::new())?;
    let cp = message.get_root::<car_params::Reader<'_>>()?;
    let brand = cp.get_brand()?.to_str()?;
    Ok(Options {
        prefer_corner_radar: brand == "hyundai"
            && corner_mode > 0
            && cp.get_ext_flags() & (4096 | 8192 | 16384) != 0,
        enable_radar_tracks: if brand == "hyundai" {
            radar_mode
        } else if cp.get_radar_unavailable() {
            -2
        } else {
            1
        },
        front_radar_measurement_delay_s: if brand == "volkswagen" && cp.get_flags() & 16 != 0 {
            0.
        } else {
            maximum(0., f64::from(cp.get_radar_delay()))
        },
        production_live_tracks: true,
        ..Options::default()
    })
}

/// Radars confirmed to publish liveTracks at about 20Hz. The default model-only
/// poll caps every topic at the 20Hz wake rate; polling liveTracks exposes its
/// real rate, so another radar needs its own rate check before it is added.
fn polls_live_tracks(brand: &str, car: &str, ext_flags: u32, radar_mode: i32) -> bool {
    const RADAR_GROUP1: u32 = 1 << 7;
    const BOSCH_RADAR: u32 = 1 << 17;
    let bosch = ext_flags & BOSCH_RADAR != 0;
    let nx4_group1 = car == "HYUNDAI_TUCSON_4TH_GEN" && ext_flags & RADAR_GROUP1 != 0;
    brand == "hyundai" && radar_mode > 0 && (bosch || nx4_group1)
}

/// Bosch and Tucson NX4 Group 1 subscriptions consume both conflated 20Hz
/// streams. Otherwise, when radar and model arrive almost together, drifting
/// clocks discard alternating radar publications and a healthy radar measures
/// as 10Hz, below the 11.2Hz validity limit. Model updates remain the sole
/// controller/publication trigger.
pub fn subscriptions(
    bytes: &[u8],
    radar_mode: i32,
) -> Result<openpilot_messaging::state::Options, Error> {
    let message = serialize::read_message(bytes, ReaderOptions::new())?;
    let cp = message.get_root::<car_params::Reader<'_>>()?;
    let mut options = crate::daemon::options();
    if polls_live_tracks(
        cp.get_brand()?.to_str()?,
        cp.get_car_fingerprint()?.to_str()?,
        cp.get_ext_flags(),
        radar_mode,
    ) {
        options.poll =
            openpilot_messaging::state::Poll::Many(vec!["modelV2".into(), "liveTracks".into()]);
    }
    Ok(options)
}

#[cfg(test)]
mod tests;
