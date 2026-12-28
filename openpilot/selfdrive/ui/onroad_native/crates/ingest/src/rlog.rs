//! 이어 붙은 이벤트를 차례로 꺼낸다. 압축은 풀려 있어야 한다.

use capnp::message::ReaderOptions;
use capnp::serialize::read_message_from_flat_slice_no_alloc;
use model::Device;

use crate::decode::{DecodeError, service_of};
use crate::inputs::FileValues;
use crate::log_capnp::{event, init_data};
use crate::service::Service;
use crate::settings::{self, Lookup};

/// 기록에 담긴 이벤트 하나.
#[derive(Clone, Copy, Debug)]
pub struct LoggedEvent<'a> {
    pub bytes: &'a [u8],
    pub logged_ns: u64,
    pub time_sample: Option<(bool,u64)>,
    /// 화면이 쓰는 서비스가 아니면 없다
    pub service: Option<Service>,
}

/// 끝이 잘린 기록이면 마지막에 오류를 한 번 내고 멈춘다.
pub struct Events<'a> {
    rest: &'a [u8],
}

impl<'a> Events<'a> {
    pub const fn new(log: &'a [u8]) -> Self {
        Self { rest: log }
    }

    fn take(&mut self) -> Result<LoggedEvent<'a>, DecodeError> {
        let whole = self.rest;
        let message = read_message_from_flat_slice_no_alloc(&mut self.rest, ReaderOptions::new())?;
        let event = message.get_root::<event::Reader>()?;
        let bytes = &whole[..whole.len() - self.rest.len()];
        let time_sample = if !event.get_valid() { None } else {
            match event.which() {
                Ok(event::Which::Clocks(Ok(c))) => Some((false,c.get_wall_time_nanos())),
                // 위치를 잡기 전에도 수신기 시각은 맞을 수 있다. 시계와 2초 안에서 맞을 때만 쓴다.
                Ok(event::Which::GpsLocationExternal(Ok(g))) => {
                    u64::try_from(g.get_unix_timestamp_millis()).ok()
                       .and_then(|t| t.checked_mul(1_000_000)).map(|t| (true,t))
                }
                _ => None,
            }
        };
        Ok(LoggedEvent { bytes, time_sample, logged_ns: event.get_log_mono_time(), service: service_of(event) })
    }
}

impl<'a> Iterator for Events<'a> {
    type Item = Result<LoggedEvent<'a>, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let item = self.take();
        if item.is_err() {
            self.rest = &[];
        }
        Some(item)
    }
}

/// 기록이 시작될 때 적어 둔 것. 그때의 설정과 시각이다.
#[derive(Clone, Debug)]
pub struct Start {
    pub device: Device,
    pub files: FileValues,
    /// 1970년부터의 시각(ns). 기기의 시계가 아직 맞지 않았을 수 있다
    pub wall_ns: u64,
}

/// `initData` 이벤트이면 읽는다.
pub fn start(mut event: &[u8]) -> Option<Start> {
    let message = read_message_from_flat_slice_no_alloc(&mut event, ReaderOptions::new()).ok()?;
    let event = message.get_root::<event::Reader>().ok()?;
    let Ok(event::Which::InitData(Ok(init))) = event.which() else { return None };
    let files = FileValues {
        settings: settings::read(&init),
        gap: settings::gap(&init),
        always_on_monitor: settings::flag(&init, "AlwaysOnDM"),
        record_audio: settings::flag(&init, "RecordAudio"),
        saved_max_lateral_accel: settings::saved_max_lateral_accel(&init),
        ..FileValues::default()
    };
    let mici = init.get_device_type() == Ok(init_data::DeviceType::Mici);
    let device = if mici { Device::C4 } else { Device::C3 };
    Some(Start { device, files, wall_ns: init.get_wall_time_nanos() })
}

/// `modelV2` 이벤트이면 모델이 본 도로 카메라의 장면 번호.
pub fn seen_frame(mut event: &[u8]) -> Option<u32> {
    let message = read_message_from_flat_slice_no_alloc(&mut event, ReaderOptions::new()).ok()?;
    let event = message.get_root::<event::Reader>().ok()?;
    let Ok(event::Which::ModelV2(Ok(model))) = event.which() else { return None };
    Some(model.get_frame_id())
}

impl Lookup for init_data::Reader<'_> {
    fn look<T>(&self, key: &str, see: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let entries = self.get_params().ok()?.get_entries().ok()?;
        let entry = entries.iter().find(|entry| entry.get_key().is_ok_and(|name| name == key))?;
        entry.get_value().ok().map(see)
    }
}

#[cfg(test)]
mod tests {
    use capnp::message::Builder;
    use capnp::serialize::write_message_to_words;

    use super::*;

    #[test]
    fn the_settings_of_that_drive_come_back() {
        let mut message = Builder::new_default();
        let mut init = message.init_root::<event::Builder>().init_init_data();
        init.set_wall_time_nanos(7);
        let mut entries = init.init_params().init_entries(2);
        for (i, (key, value)) in [("IsMetric", "0"), ("ShowTpms", "2")].into_iter().enumerate() {
            let mut entry = entries.reborrow().get(i as u32);
            entry.set_key(key).unwrap();
            entry.set_value(value.as_bytes()).unwrap();
        }
        let found = start(&write_message_to_words(&message)).unwrap();
        assert_eq!((found.wall_ns, found.files.settings.metric), (7, false));
        assert_eq!((found.files.settings.show_tpms, found.files.settings.show_radar_info), (2, 1));

        let mut other = Builder::new_default();
        other.init_root::<event::Builder>().init_car_state();
        assert!(start(&write_message_to_words(&other)).is_none());
    }
}

/// 재생 화면의 날짜와 시각. 기기 시계와 GPS 시각이 서로 맞을 때만 준다.
/// 위치는 읽지 않고, 뒤로 간 기록과 앞날의 시각은 쓰지 않는다.
#[derive(Default)]
pub struct VerifiedClock {
    samples: [Option<(u64,u64)>;2],
}
impl VerifiedClock {
    pub fn push(&mut self, e: &LoggedEvent<'_>) {
        if let Some((gps,t)) = e.time_sample {
            let s = &mut self.samples[usize::from(gps)];
            if s.is_none_or(|(last,_)| e.logged_ns >= last) { *s=Some((e.logged_ns,t)); }
        }
    }
    pub fn wall(&self, now:u64) -> Option<u64> {
        let read=|index: usize, max_age: u64| -> Option<u64> {
            let (at,t) = self.samples[index]?;
            let age=now.checked_sub(at)?;
            if age > max_age || t < 1_577_836_800_000_000_000 {return None}
            t.checked_add(age)
        };
        let clock=read(0,15_000_000_000)?;
        let gps=read(1,1_000_000_000)?;
        (clock.abs_diff(gps)<=2_000_000_000).then_some(clock)
    }
}
#[test]
fn strict_clock_requires_two_recent_consistent_sources() {
    let epoch=1_800_000_000_000_000_000;
    let mut c=VerifiedClock::default();
    let e=LoggedEvent{bytes:&[],logged_ns:5,service:None,time_sample:Some((false,epoch))};
    c.push(&e);
    assert_eq!(c.wall(5),None);
    c.push(&LoggedEvent{time_sample:Some((true,epoch+2_000_000_000)),..e});
    assert_eq!(c.wall(4),None);
    assert_eq!(c.wall(6),Some(epoch+1));
    assert_eq!(c.wall(1_000_000_006),None);
    c.push(&LoggedEvent{time_sample:Some((true,epoch+2_000_000_001)),..e});
    assert_eq!(c.wall(5),None);
}
