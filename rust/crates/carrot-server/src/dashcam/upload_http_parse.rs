use super::{paths, Failure};
use crate::{param_changes::text, Error, Value};
use openpilot_dashcam_upload::catalog::{Scope, PIN_SEGMENT_LIMIT};

pub(super) fn selection(body: &Value, pin: bool) -> Result<(Vec<String>, Scope), Failure> {
    if !pin {
        return Ok((segments(body)?, Scope::Configured(include_all_files(body)?)));
    }
    let invalid = || Failure::http(400, "원본전송에는 비어 있지 않은 구간 목록만 지정하세요.");
    if !matches!(body, Value::Object(fields) if fields.len() == 1) {
        return Err(invalid());
    }
    let values = match body.get("segments") {
        Value::Array(values) if values.len() > PIN_SEGMENT_LIMIT => {
            return Err(Failure::http(
                400,
                "원본전송은 한 번에 최대 64개 구간까지 가능합니다.",
            ));
        }
        Value::Array(values) if !values.is_empty() => values,
        _ => return Err(invalid()),
    };
    let names = values
        .iter()
        .map(|value| {
            if !matches!(value, Value::Text(_)) {
                return Err(invalid());
            }
            let name = value.string().map_err(|_| invalid())?;
            if name.trim() != name || name.is_empty() {
                return Err(invalid());
            }
            Ok(name)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((names, Scope::Pin))
}

pub(super) fn object(body: &Value) -> Result<(), Failure> {
    if matches!(body, Value::Object(_)) {
        Ok(())
    } else {
        Err(Error::Source(format!(
            "'{}' object has no attribute 'get'",
            body.type_name()
        ))
        .into())
    }
}
pub(super) fn segments(body: &Value) -> Result<Vec<String>, Failure> {
    if !matches!(body, Value::Object(_)) {
        return Err(Failure::http(400, "invalid upload request"));
    }
    include_all_files(body)?;
    let values = match body.get("segments") {
        Value::Array(values) => values.as_slice(),
        _ => {
            let one = body.get("segment");
            if one.truth() {
                std::slice::from_ref(one)
            } else {
                &[]
            }
        }
    };
    let segments = values
        .iter()
        .filter(|value| value.truth())
        .map(|value| {
            paths::safe_segment(&text::string(value, false)?)?
                .string()
                .map_err(Error::from)
                .map_err(Failure::from)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if segments.is_empty() {
        return Err(Failure::http(400, "missing segments"));
    }
    Ok(segments)
}
pub(super) fn cancel_id(body: &Value) -> Result<String, Failure> {
    object(body)?;
    let id = body.get("id");
    let id = if id.truth() { id } else { body.get("job_id") };
    text::stripped(id, true)?
        .string()
        .map_err(Error::from)
        .map_err(Failure::from)
}

pub(super) fn include_all_files(body: &Value) -> Result<bool, Failure> {
    if !matches!(body, Value::Object(_)) {
        return Err(Failure::http(400, "invalid upload request"));
    }
    if !body.has("includeAllFiles") {
        return Ok(false);
    }
    match body.get("includeAllFiles") {
        Value::Bool(value) => Ok(*value),
        _ => Err(Failure::http(400, "includeAllFiles must be a boolean")),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pin_accepts_only_the_explicit_selection() {
        for input in [
            r#"{"segment":"a--0"}"#,
            r#"{"segments":[]}"#,
            r#"{"segments":["a--0",null]}"#,
            r#"{"segments":["a--0"],"includeAllFiles":true}"#,
            r#"{"segments":["a--0"],"url":"https://example.invalid"}"#,
        ] {
            assert!(matches!(
                selection(&Value::parse(input).unwrap(), true),
                Err(Failure::Http { status: 400, .. })
            ));
        }
        let body = Value::parse(r#"{"segments":["a--0"]}"#).unwrap();
        assert_eq!(
            selection(&body, true).unwrap(),
            (vec!["a--0".into()], Scope::Pin)
        );
        assert_eq!(selection(&body, false).unwrap().1, Scope::Configured(false));
    }
    #[test]
    fn scope_rejects_nonboolean_before_segment_validation() {
        for input in ["null", "[]", "1", "true"] {
            assert!(matches!(
                segments(&Value::parse(input).unwrap()),
                Err(Failure::Http { status: 400, .. })
            ));
        }
        for input in ["null", "0", "1", "\"true\"", "[]", "{}"] {
            let body = Value::parse(&format!("{{\"includeAllFiles\":{input}}}")).unwrap();
            assert!(
                matches!(segments(&body),Err(Failure::Http{status:400,message}) if message=="includeAllFiles must be a boolean")
            );
        }
        assert!(!include_all_files(&Value::parse("{}").unwrap()).unwrap());
        assert!(include_all_files(&Value::parse("{\"includeAllFiles\":true}").unwrap()).unwrap());
    }
}
