use super::*;
use carrot_platform::BRIGHTNESS_KEY as LIGHT;
use std::{fs, path::Path};

const VOICE: &str = "SoundLanguageSetting";
const INPUT: &str = r#"{"ShowCustomBrightness":42,"SoundLanguageSetting":"ko"}"#;

fn fixture(test: impl FnOnce(&Path, &Params)) {
    let root = std::env::temp_dir().join(format!("cw-restore-{}", getrandom::u64().unwrap()));
    fs::create_dir_all(root.join("d")).unwrap();
    for (key, value) in [(LIGHT, "37"), (VOICE, "auto"), ("CarName", "KIA EXAMPLE")] {
        fs::write(root.join("d").join(key), value).unwrap();
    }
    test(&root, &Params::open(&root, "d").unwrap());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn lead_handoff_never_normalizes_invalid_storage_or_backups_into_an_opt_in() {
    use carrot_protocol::settings::SettingValue;
    let key = carrot_platform::LEAD_HANDOFF;
    fixture(|root, params| {
        let files = StateFiles::open(root).unwrap();
        let path = root.join("d").join(key);
        let backup = || super::super::export(params).unwrap()[key].clone();
        assert_eq!(backup(), "0");
        assert!(!path.exists());
        for raw in [b"2".as_slice(), b"0.8", b"01", b"1\n", b"+1", b"\xff", b""] {
            fs::write(&path, raw).unwrap();
            assert_eq!(backup(), "0");
            assert_eq!(params.setting_int(key).unwrap(), 0);
            for editable in [true, false] {
                assert_eq!(
                    read(params, editable).unwrap().0.values[key],
                    SettingValue::Number(0)
                );
            }
            assert_eq!(fs::read(&path).unwrap(), raw);
        }
        fs::write(&path, "0").unwrap();
        for bad in ["2", "0.8", "true", "1.0", r#""01""#, r#""1\n""#, r#""+1""#] {
            let payload = format!(r#"{{"{key}":{bad}}}"#);
            let result = preview(&files, params, &payload).unwrap();
            assert!(result.changes.is_empty());
            assert_eq!(result.skipped, [key]);
        }
        for value in [1, 0] {
            let payload = format!(r#"{{"{key}":{value}}}"#);
            let result = preview(&files, params, &payload).unwrap();
            assert_eq!(result.changes[0].key, key);
            let restore = BackupRestore {
                payload,
                expected_revision: result.revision.unwrap(),
                keys: vec![key.into()],
            };
            apply(&files, root, "d", restore, None).unwrap();
            assert_eq!(backup(), value.to_string());
            assert_eq!(params.setting_int(key).unwrap(), value);
        }
    });
}

fn selection(files: &StateFiles, params: &Params) -> BackupRestore {
    let preview = preview(files, params, INPUT).unwrap();
    BackupRestore {
        payload: INPUT.into(),
        expected_revision: preview.revision.unwrap(),
        keys: preview.changes.into_iter().map(|row| row.key).collect(),
    }
}

#[test]
fn failed_copy_stops_before_put_and_retry_keeps_the_original_batch() {
    fixture(|root, params| {
        let files = StateFiles::read_only(root).unwrap();
        let patch = selection(&files, params);
        assert_eq!(patch.keys, [LIGHT, VOICE]);
        assert!(matches!(
            apply(&files, root, "d", patch, None),
            Err(Unavailable)
        ));
        assert_eq!(params.setting_int(LIGHT).unwrap(), 37);
        assert_eq!(params.setting_text(VOICE).unwrap(), "auto");

        let files = StateFiles::open(root).unwrap();
        let stale = selection(&files, params);
        let plan = select(&files, params, &stale).unwrap();
        let batch = SettingsBatch::open(root, "d").unwrap();
        let (writer, prepared) = batch.prepare(&plan.targets).unwrap();
        let result = apply_with(
            &files,
            writer.params(),
            &stale,
            &plan,
            None,
            |_| Ok(()),
            || {
                assert_eq!(previous(&files).unwrap().values.len(), 2);
                // Lose exactly one prepared file after saving the original values.
                let pending = fs::read_dir(root)
                    .unwrap()
                    .flatten()
                    .find(|file| {
                        file.file_name()
                            .to_string_lossy()
                            .starts_with(&format!(".{VOICE}."))
                    })
                    .unwrap();
                fs::remove_file(pending.path()).unwrap();
                prepared.publish(&writer).is_ok()
            },
        )
        .unwrap();
        drop(writer);
        assert_eq!(result.applied, [LIGHT]);
        assert_eq!(result.failed, [VOICE]);
        assert!(!result.incomplete);
        assert!(matches!(
            apply(&files, root, "d", stale, None),
            Err(Conflict)
        ));
        let saved = files.read(StateFile::BeforeRestore).unwrap().unwrap();
        let light = params.setting_with_version(LIGHT).unwrap();
        drop(files);

        let files = StateFiles::open(root).unwrap();
        let retry = selection(&files, params);
        assert_eq!(retry.keys, result.failed);
        let result = apply(&files, root, "d", retry, None).unwrap();
        assert_eq!(result.applied, [VOICE]);
        assert!(result.failed.is_empty() && !result.incomplete);
        assert_eq!(params.setting_with_version(LIGHT).unwrap(), light);
        assert_eq!(
            files.read(StateFile::BeforeRestore).unwrap().unwrap(),
            saved
        );
        let before = previous(&files).unwrap().values;
        assert_eq!(before[LIGHT], "37");
        assert_eq!(before[VOICE], "auto");
    });
}

#[test]
fn distinguish_unconfirmed_values_from_unchanged_failures() {
    fixture(|root, params| {
        let files = StateFiles::open(root).unwrap();
        let patch = selection(&files, params);
        let plan = select(&files, params, &patch).unwrap();
        let batch = SettingsBatch::open(root, "d").unwrap();
        let (writer, prepared) = batch.prepare(&plan.targets).unwrap();
        let result = apply_with(
            &files,
            writer.params(),
            &patch,
            &plan,
            None,
            |_| Ok(()),
            || {
                fs::remove_file(root.join("d").join(LIGHT)).unwrap();
                prepared.publish(&writer).is_ok()
            },
        )
        .unwrap();
        assert!(result.incomplete);
        assert_eq!(result.applied, [VOICE]);
        assert_eq!(result.failed, [LIGHT]);
        assert!(selection(&files, params).keys.is_empty());
    });
}

#[test]
fn an_unwritable_history_never_turns_confirmed_values_into_retries() {
    fixture(|root, params| {
        let files = StateFiles::open(root).unwrap();
        // A damaged log recovers. A directory in its place cannot be replaced.
        fs::create_dir_all(root.join("state/param_changes.jsonl")).unwrap();
        let patch = selection(&files, params);
        let result = apply(&files, root, "d", patch, Some(&audit::Observer::default())).unwrap();
        assert!(result.history_failed);
        assert_eq!(result.applied, [LIGHT, VOICE]);
        assert!(result.failed.is_empty() && !result.incomplete);
        assert!(selection(&files, params).keys.is_empty());
    });
}

#[test]
fn native_change_during_preparation_discards_the_batch_before_saving_a_copy() {
    fixture(|root, params| {
        let files = StateFiles::open(root).unwrap();
        let patch = selection(&files, params);
        let plan = select(&files, params, &patch).unwrap();
        let batch = SettingsBatch::open(root, "d").unwrap();
        fs::write(root.join("d").join(LIGHT), "41").unwrap();
        let (writer, prepared) = batch.prepare(&plan.targets).unwrap();
        let outcome = apply_with(
            &files,
            writer.params(),
            &patch,
            &plan,
            None,
            |_| Ok(()),
            || prepared.publish(&writer).is_ok(),
        );
        assert!(matches!(outcome, Err(Conflict)));
        assert!(previous(&files).unwrap().values.is_empty());
        assert_eq!(params.setting_int(LIGHT).unwrap(), 41);
        assert_eq!(params.setting_text(VOICE).unwrap(), "auto");
        assert!(
            fs::read_dir(root)
                .unwrap()
                .flatten()
                .all(|e| e.path().extension().is_none_or(|s| s != "tmp"))
        );
    });
}
