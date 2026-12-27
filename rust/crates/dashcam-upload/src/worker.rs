use crate::{
    failure_log, metadata, pin,
    state::{Clock, Finish, Progress},
    Error,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub root: PathBuf,
    pub base_url: String,
    pub token: String,
    pub metadata: Value,
    pub webhook: String,
    pub concurrency: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_upload: Option<PathBuf>,
}
pub fn pin_device_id(params: Option<&openpilot_params::Params>) -> Result<String, Error> {
    let device = params
        .and_then(|params| params.get("DongleId").ok().flatten())
        .and_then(|value| String::from_utf8(value).ok())
        .unwrap_or_default();
    let device = device.trim();
    validate_pin_id(device)?;
    Ok(device.to_owned())
}

fn validate_pin_id(device: &str) -> Result<(), Error> {
    if !(8..=64).contains(&device.len())
        || !device
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        || device == "UnregisteredDevice"
    {
        return Err(Error::Http {
            status: 409,
            text: "원본전송에 필요한 기기 식별자(DongleId)를 확인할 수 없습니다.".into(),
        });
    }
    Ok(())
}

impl Settings {
    fn for_pin(
        root: PathBuf,
        params: &openpilot_params::Params,
        nx4_marker: &Path,
    ) -> Result<Self, Error> {
        let device = pin_device_id(Some(params))?;
        let car = metadata::pin_car_name(params, nx4_marker);
        Ok(Self {
            root,
            base_url: openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL.into(),
            token: String::new(),
            metadata: serde_json::json!({"deviceId": device, "carName": car}),
            webhook: String::new(),
            concurrency: 3,
            private_upload: None,
        })
    }

    pub fn for_runtime(logger: &mut openpilot_logging::producer::Logger) -> Result<Self, Error> {
        let params = openpilot_params::Params::for_runtime()
            .map_err(|error| Error::Runtime(error.to_string()))?;
        let environment = [
            "CARROT_DEVICE_SERIAL",
            "DEVICE_SERIAL",
            "SERIAL",
            "CARROT_DISCORD_WEBHOOK_URL",
            "DISCORD_WEBHOOK_URL",
            "CARROT_DISCORD_WEBHOOK_DISABLE",
            "CARROT_WEB_UPLOAD_CONCURRENCY",
        ]
        .into_iter()
        .map(|key| {
            let value = match env::var(key) {
                Ok(value) => value,
                Err(env::VarError::NotPresent) => String::new(),
                Err(error) => return Err(Error::Runtime(error.to_string())),
            };
            Ok((key.to_owned(), value))
        })
        .collect::<Result<BTreeMap<_, _>, Error>>()?;
        let (repo, settings) = metadata::runtime_paths();
        let private_upload = settings.with_file_name("private_upload.json");
        let (base_url, token) = if openpilot_web_upload::WebDav::load(&private_upload)
            .map_err(openpilot_web_upload::Error::from)?
            .is_some()
        {
            (String::new(), String::new())
        } else {
            let upload_environment = openpilot_web_upload::Environment::for_runtime()
                .map_err(|error| Error::Runtime(error.to_string()))?;
            metadata::target_settings(&settings, &upload_environment)?
        };
        Ok(Self {
            root: "/data/media/0/realdata".into(),
            base_url,
            token,
            private_upload: Some(private_upload),
            metadata: metadata::upload_metadata(
                Some(&params),
                &repo,
                &environment,
                &metadata::hardware_serial(),
                logger,
            ),
            webhook: metadata::webhook_url(Some(&params), &environment, logger),
            concurrency: concurrency(
                environment
                    .get("CARROT_WEB_UPLOAD_CONCURRENCY")
                    .map(String::as_str),
            ),
        })
    }
}
pub fn concurrency(value: Option<&str>) -> usize {
    let value = value.filter(|s| !s.is_empty()).unwrap_or("3").trim();
    let negative = value.starts_with('-');
    let value = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (mut number, mut digits, mut needs_digit) = (0usize, 0usize, true);
    for character in value.chars() {
        if character == '_' && !needs_digit {
            needs_digit = true;
        } else if let Some(digit) = crate::catalog::decimal_digit(character) {
            number = (number * 10 + usize::from(digit)).min(6);
            digits += 1;
            needs_digit = false;
        } else {
            return 3;
        }
    }
    if needs_digit || digits > 4300 {
        3
    } else if negative {
        1
    } else {
        number.max(1)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub parent_pid: u32,
    #[serde(default)]
    pub include_all_files: bool,
    pub root: PathBuf,
    pub id: String,
    pub segments: Vec<String>,
    pub settings: Option<Settings>,
}

// A Pin request deliberately has no ordinary "segments" field. An older
// worker must reject it instead of falling back to the configured destination.
#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Launch {
    Pin {
        parent_pid: u32,
        root: PathBuf,
        pin_segments: pin::Manifest,
    },
    Configured(Request),
}

pub(crate) enum Selection {
    Configured(bool),
    Pin(Vec<pin::Opened>),
}

impl Launch {
    fn parent_pid(&self) -> u32 {
        match self {
            Self::Pin { parent_pid, .. } => *parent_pid,
            Self::Configured(request) => request.parent_pid,
        }
    }

    fn prepare(
        self,
        logger: &mut openpilot_logging::producer::Logger,
    ) -> Result<(Settings, Vec<String>, Selection), Error> {
        match self {
            Self::Pin {
                root, pin_segments, ..
            } => {
                let opened = pin::prepare(&root, &pin_segments)?;
                let params = openpilot_params::Params::for_runtime()
                    .map_err(|error| Error::Runtime(error.to_string()))?;
                let settings = Settings::for_pin(
                    root,
                    &params,
                    Path::new("/data/carrot/state/tuna_tucson_nx4_2024"),
                )?;
                let segments = pin_segments.into_iter().map(|(name, _)| name).collect();
                Ok((settings, segments, Selection::Pin(opened)))
            }
            Self::Configured(request) => {
                let mut settings = request
                    .settings
                    .map_or_else(|| Settings::for_runtime(logger), Ok)?;
                settings.root = request.root;
                Ok((
                    settings,
                    request.segments,
                    Selection::Configured(request.include_all_files),
                ))
            }
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Touch,
    Append {
        text: String,
    },
    Progress {
        patch: Progress,
    },
    Context {
        metadata: Value,
        remote_base_path: String,
    },
    Partial {
        results: Vec<Value>,
    },
    Finish {
        patch: Finish,
    },
}
#[derive(Serialize, Deserialize)]
pub struct Packet {
    pub clock: Clock,
    #[serde(flatten)]
    pub event: Event,
}
pub fn clock() -> Clock {
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |time| time.as_secs_f64());
    let mono = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    Clock {
        wall,
        monotonic: mono.tv_sec as f64 + mono.tv_nsec as f64 * 1e-9,
    }
}
#[derive(Clone)]
pub(crate) struct Output(Arc<Mutex<io::Stdout>>);
impl Output {
    pub(crate) fn emit(&self, event: Event) -> Result<(), Error> {
        let mut writer = self
            .0
            .lock()
            .map_err(|error| Error::Runtime(error.to_string()))?;
        serde_json::to_writer(
            &mut *writer,
            &Packet {
                clock: clock(),
                event,
            },
        )?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        Ok(())
    }
}
pub fn run() -> Result<(), Error> {
    rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))
        .map_err(std::io::Error::from)?;
    let mut first = String::new();
    io::stdin().read_line(&mut first)?;
    let launch: Launch = serde_json::from_str(&first)?;
    if rustix::process::getppid().map(|pid| pid.as_raw_pid() as u32) != Some(launch.parent_pid()) {
        return Err(Error::Runtime("upload manager no longer exists".into()));
    }
    let output = Output(Arc::new(Mutex::new(io::stdout())));
    let canceled = Arc::new(AtomicBool::new(false));
    let control = canceled.clone();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if line.is_ok_and(|line| line == "cancel") {
                control.store(true, Ordering::Release);
            }
        }
    });
    let mut logger = openpilot_logging::producer::Factory::for_runtime()?.logger();
    let mut failure = failure_log::Report::default();
    let result = launch
        .prepare(&mut logger)
        .and_then(|(settings, segments, selection)| {
            failure.start(&settings, segments.len());
            crate::engine::run(
                settings,
                segments,
                selection,
                canceled,
                output.clone(),
                &mut failure,
            )
        });
    // Write before reporting: the manager may stop this process after Finish.
    match result {
        Ok(patch) => {
            if !patch.ok {
                failure.write(&patch);
            }
            output.emit(Event::Finish { patch })
        }
        Err(error) => {
            let patch = Finish {
                ok: false,
                result: Some(serde_json::json!({"ok":false,"error":error.to_string()})),
                error: Some(error.to_string()),
                status: None,
            };
            failure.write(&patch);
            output.emit(Event::Append {
                text: format!("FAILED: {error}"),
            })?;
            output.emit(Event::Finish { patch })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_params::Params;
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn pin_session_sends_only_device_and_car_to_the_fixed_receiver() {
        let temp = tempfile::tempdir().unwrap();
        let params = Params::open(temp.path(), "d").unwrap();
        let marker = temp.path().join("marker");
        fs::write(&marker, b"").unwrap();
        params.put("DongleId", b"test_device").unwrap();
        params
            .put("CarSelected3", b"Hyundai Tucson Hybrid 2022-24")
            .unwrap();
        params.put("CarName", b"HYUNDAI_TUCSON_4TH_GEN").unwrap();
        params.put("HardwareSerial", b"never-send-this").unwrap();
        let settings = Settings::for_pin("/unused".into(), &params, &marker).unwrap();
        assert_eq!(
            settings.base_url,
            openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL
        );
        assert!(settings.private_upload.is_none());
        assert!(settings.token.is_empty() && settings.webhook.is_empty());
        assert_eq!(
            settings.metadata,
            json!({"deviceId":"test_device","carName":"TUCSON NX4 2024"})
        );
        let fields = metadata::fields(&settings.metadata).unwrap();
        let payload = openpilot_web_upload::session_payload(&fields, "dashcam").unwrap();
        let payload: Value = serde_json::from_str(&payload.to_json().unwrap()).unwrap();
        assert_eq!(
            payload,
            json!({"deviceId":"test_device","carName":"TUCSON NX4 2024","purpose":"dashcam"})
        );
        for invalid in ["unknown", "UnregisteredDevice", "", "invalid/id"] {
            params.put("DongleId", invalid.as_bytes()).unwrap();
            assert!(Settings::for_pin("/unused".into(), &params, &marker).is_err());
        }
    }

    #[test]
    fn pin_alias_requires_the_exact_selection_and_a_local_empty_file() {
        let temp = tempfile::tempdir().unwrap();
        let params = Params::open(temp.path(), "d").unwrap();
        let marker = temp.path().join("marker");
        let name = || metadata::pin_car_name(&params, &marker);
        let tucson = "Hyundai Tucson Hybrid 2022-24";
        params.put("CarSelected3", tucson.as_bytes()).unwrap();
        assert_eq!(name(), tucson);
        fs::write(&marker, b"private contents").unwrap();
        assert_eq!(name(), tucson);
        fs::remove_file(&marker).unwrap();
        let empty = temp.path().join("empty");
        fs::write(&empty, b"").unwrap();
        symlink(&empty, &marker).unwrap();
        assert_eq!(name(), tucson);
        fs::remove_file(&marker).unwrap();
        fs::rename(empty, &marker).unwrap();
        assert_eq!(name(), "TUCSON NX4 2024");
        params.put("CarName", b"HYUNDAI_TUCSON_4TH_GEN").unwrap();
        for (selected, expected) in [
            ("Hyundai Tucson 2023-24", "Hyundai Tucson 2023-24"),
            (" Kia EV4 2025\n", "Kia EV4 2025"),
            (
                "Kia EV6 (with HDA II) 2022-24",
                "Kia EV6 _with HDA II_ 2022-24",
            ),
            ("Škoda Octavia 2015-19", "Skoda Octavia 2015-19"),
            ("MOCK", "HYUNDAI_TUCSON_4TH_GEN"),
        ] {
            params.put("CarSelected3", selected.as_bytes()).unwrap();
            assert_eq!(name(), expected);
        }
    }

    #[test]
    fn pin_rejects_unsafe_or_missing_labels_without_sending_other_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let params = Params::open(temp.path(), "d").unwrap();
        let marker = temp.path().join("missing");
        let name = || metadata::pin_car_name(&params, &marker);
        assert_eq!(name(), "Unknown Car");
        params.put("CarName", b"None").unwrap();
        for invalid in [
            "",
            "NONE",
            "mock",
            "unknown",
            "null",
            "-",
            "..",
            "../route",
            "a\\b",
            "a%2Fb",
            "a?b",
            "a#b",
            "a\nb",
            "a\0b",
            &"a".repeat(97),
        ] {
            params.put("CarSelected3", invalid.as_bytes()).unwrap();
            assert_eq!(name(), "Unknown Car", "{invalid:?}");
        }
        params.put("CarSelected3", b"car\xff").unwrap();
        params.put("CarName", b"../unsafe").unwrap();
        assert_eq!(name(), "Unknown Car");
        params.put("CarName", b"KIA_EV4").unwrap();
        assert_eq!(name(), "KIA_EV4");
    }

    #[test]
    fn pin_worker_protocol_rejects_mixed_requests_and_cannot_fall_back() {
        let mut pin = json!({"parent_pid":9,"root":"/test","pin_segments":[]});
        assert!(matches!(
            serde_json::from_value::<Launch>(pin.clone()),
            Ok(Launch::Pin { .. })
        ));
        assert!(serde_json::from_value::<Request>(pin.clone()).is_err());
        pin["include_all_files"] = json!(true);
        assert!(serde_json::from_value::<Launch>(pin.clone()).is_err());
        pin["id"] = json!("test");
        pin["segments"] = json!(["abc--0"]);
        assert!(serde_json::from_value::<Launch>(pin.clone()).is_err());
        pin.as_object_mut().unwrap().remove("pin_segments");
        assert!(matches!(
            serde_json::from_value::<Launch>(pin),
            Ok(Launch::Configured(_))
        ));
    }
}
