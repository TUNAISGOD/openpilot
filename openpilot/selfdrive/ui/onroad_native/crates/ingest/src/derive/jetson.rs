//! 실제로 도는 젯슨 모델의 이름과 지연. TUNA `ui-application` 의 `onroad/hud/jetson.rs` 와 같은 간격으로 본다.

use super::Frame;
use crate::decode::Profile;
use crate::inputs::LinkFile;
use crate::service::Service as S;

const EVERY_NS: u64 = 250_000_000;

#[derive(Debug, Default)]
pub(crate) struct JetsonWatch {
    due_ns: u64,
    /// 앞서 본 연결과 프레임. 프레임이 넘어가야 지연을 새 값으로 친다
    before: Option<(String, u32)>,
    pub shown: Jetson,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) enum Jetson {
    /// 상태 파일을 읽지 않는 재생. 프레임에 실린 것만 안다
    #[default]
    Unread,
    /// 이름표를 그대로 둔다
    Absent,
    /// 이어졌지만 아직 이 모델로 달리지 않는다
    Standby,
    Running { name: String, latency_ms: Option<f32>, temp_c: Option<f32>, warning: String },
}

impl JetsonWatch {
    pub fn update(&mut self, frame: &Frame) {
        let now = frame.link.now_ns();
        // 기록을 되감으면 시각이 뒤로 간다.
        let unread = self.shown == Jetson::Unread;
        if !unread && now < self.due_ns && self.due_ns - now <= EVERY_NS {
            return;
        }
        self.due_ns = now + EVERY_NS;
        let link = match &frame.inputs.files.jetson {
            LinkFile::Unread => {
                self.shown = Jetson::Unread;
                return;
            }
            LinkFile::Absent => {
                (self.shown, self.before) = (Jetson::Absent, None);
                return;
            }
            LinkFile::Ready(link) => link,
        };
        let model = &frame.msg.model;
        let same = !model.generation.is_empty() && model.generation == link.generation;
        let measured = model.jetson_ms.filter(|_| same && frame.link.healthy(S::ModelV2));
        let name = match &link.grid8 {
            None => Some(link.name.as_str()),
            Some(names) => {
                let session = model.session.filter(|_| frame.fresh(S::ModelV2, 0.15));
                let name = session.and_then(|(profile, _)| names[usize::from(profile == Profile::Noo)]);
                name.filter(|_| measured.is_some())
            }
        };
        let before = self.before.take();
        let Some(name) = name else {
            self.shown = Jetson::Standby;
            return;
        };
        let mut latency_ms = None;
        if let Some(ms) = measured {
            let moved = before.is_some_and(|(old, at)| old == model.generation && at != model.jetson_frame);
            latency_ms = moved.then_some(ms);
            self.before = Some((model.generation.clone(), model.jetson_frame));
        }
        self.shown = Jetson::Running {
            name: name.to_owned(),
            latency_ms,
            temp_c: link.temp_c,
            warning: link.warning.clone(),
        };
    }
}
