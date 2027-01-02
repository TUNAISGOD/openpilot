use crate::{
    Car, Clock, Compute, DeviceStatus, Drive, Lateral, Light, Monitor, Navigation, Plan, Road, Shell,
    Vehicle, Vision,
};

/// 사용자가 고른 표시 설정. 이름은 기존 Params 와 같다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 속도를 km/h 로. 아니면 mph
    pub metric: bool,
    pub show_device_state: i32,
    /// 0 끔 · 1 시각과 날짜 · 2 시각 · 3 날짜
    pub show_date_time: i32,
    pub show_tpms: i32,
    /// 0 끔 · 1 속도 · 2 속도와 거리 · 3 멈춘 물체까지
    pub show_radar_info: i32,
    /// C4: 0 영상과 도로 표시 · 1 영상만 · 2 도로 표시만 · 3 둘 다 없음
    pub show_model_view: i32,
    pub show_debug_ui: bool,
    /// 디버그 그래프. 0 끔 · 1 ~ 8 그래프의 종류
    pub show_plot_mode: i32,
    pub show_tire_trajectory: bool,
    /// OBD 장치를 골라 둠
    pub obd_paired: bool,
    pub share_data: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            metric: true,
            show_device_state: 1,
            show_date_time: 1,
            show_tpms: 1,
            show_radar_info: 0,
            show_model_view: 0,
            show_debug_ui: true,
            show_plot_mode: 0,
            show_tire_trajectory: false,
            obd_paired: false,
            share_data: false,
        }
    }
}

/// 디버그 그래프에 한 번에 더하는 값.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlotSample {
    /// 설정 `ShowPlotMode`의 1 ~ 8
    pub mode: i32,
    /// 지금 모르는 값은 비운다. 줄의 뜻은 그래프마다 다르다
    pub values: [Option<f32>; 3],
}

/// TUNA-RUST 에만 있는 표시(시안). 값이 없으면 원본 화면 그대로다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NooState {
    Active,
    Stock,
    Released,
    Waiting,
    NoMap,
}

impl NooState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "NOO",
            Self::Stock => "순정 지도",
            Self::Released => "입력 해제",
            Self::Waiting => "NOO 대기",
            Self::NoMap => "NOO 지도 없음",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tuna {
    pub second_reason: Option<crate::SpeedOverride>,
    /// 실제로 도는 젯슨 모델 이름. 비면 원본 배지
    pub model: String,
    pub latency_ms: Option<f32>,
    /// 연결 지연 · 불안정 경고
    pub warning: String,
    pub jetson_temp_c: Option<f32>,
    pub comma_cpu_pct: Option<f32>,
    pub noo: Option<NooState>,
    pub vision: Option<VisionCard>,
    /// 젯슨 상태 파일을 읽는 기기다. 비어 있는 온도와 지연은 모르는 값으로 적는다
    pub live: bool,
    /// 순정 내비의 도심 회전을 ATC 가 준비하는 중
    pub stock_turn: bool,
    pub lane: Option<LanePosition>,
}

/// 지금 달리는 차로. 왼쪽부터 1 이다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanePosition {
    pub index: i8,
    pub count: i8,
    /// 도로 가장자리로 확인했다. 아니면 거리로 어림한 것이다
    pub confirmed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VisionStatus {
    #[default]
    Waiting,
    Running,
    Stale,
}

/// VISION 카드. 배열은 왼쪽 · 오른쪽이다.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VisionCard {
    pub status: VisionStatus,
    pub latency_s: Option<f32>,
    /// -1 모름 · 0 점선 · 1 실선
    pub lanes: [i32; 2],
    /// 차가 알린 옆 차
    pub spots: [bool; 2],
    /// 살펴보았고 옆 차가 없다
    pub clear: [bool; 2],
}

/// 한 순간의 차와 길과 기기. 화면은 이것과 시각만 보고 그린다.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiSnapshot {
    pub drive: Drive,
    pub car: Car,
    pub lateral: Lateral,
    pub road: Road,
    pub plan: Plan,
    pub navigation: Navigation,
    pub monitor: Monitor,
    pub device: Option<DeviceStatus>,
    pub compute: Option<Compute>,
    pub vision: Option<Vision>,
    pub gps_fix: bool,
    pub recording: bool,
    pub light: Option<Light>,
    pub clock: Clock,
    pub vehicle: Vehicle,
    pub settings: Settings,
    pub shell: Shell,
    /// 디버그 그래프를 켰을 때만 있다
    pub plot: Option<PlotSample>,
    pub tuna: Option<Tuna>,
}
