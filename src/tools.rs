use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{BUILD_COMMIT, MODULE, PRODUCT, REVISION, SCHEMA_VERSION};

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const MAX_TIMEOUT_MS: u64 = 110_000;
const POLL_INTERVAL_MS: u64 = 600;

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("invalid argument: {0}")]
    Invalid(String),
    #[error("not_configured: {0}")]
    NotConfigured(String),
    #[error("offline: {0}")]
    Offline(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("relay_error: {0}")]
    Relay(String),
}

pub type LinkResult = Result<Value, LinkError>;

#[derive(Debug, Deserialize)]
struct PhoneConfig {
    endpoint: Option<String>,
    transport: Option<String>,
    #[serde(default)]
    devices: Vec<Device>,
}

#[derive(Debug, Deserialize)]
struct Device {
    device_id: String,
    token: Option<String>,
    name: Option<String>,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    endpoints: Vec<String>,
}

impl Device {
    fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.device_id)
    }
}

fn config_candidates() -> Vec<PathBuf> {
    if let Ok(path) = std::env::var("JOONS_LINK_CONFIG")
        && !path.trim().is_empty()
    {
        return vec![PathBuf::from(path)];
    }
    let mut out = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        out.push(PathBuf::from(local).join("JOONS").join("phone.json"));
    }
    if let Ok(home) = std::env::var("HOME") {
        out.push(
            PathBuf::from(&home)
                .join(".config")
                .join("joons")
                .join("phone.json"),
        );
        out.push(PathBuf::from(home).join(".joons").join("phone.json"));
    }
    out.push(PathBuf::from("/etc/joons/phone.json"));
    out
}

fn load_config() -> Result<(PathBuf, PhoneConfig), LinkError> {
    let candidates = config_candidates();
    for path in &candidates {
        if path.is_file() {
            let text = std::fs::read_to_string(path).map_err(|e| {
                LinkError::NotConfigured(format!("cannot read {}: {e}", path.display()))
            })?;
            let config: PhoneConfig = serde_json::from_str(&text).map_err(|e| {
                LinkError::NotConfigured(format!("cannot parse {}: {e}", path.display()))
            })?;
            return Ok((path.clone(), config));
        }
    }
    Err(LinkError::NotConfigured(format!(
        "no phone.json found (looked in: {}); set JOONS_LINK_CONFIG",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

fn pick_device<'a>(config: &'a PhoneConfig, wanted: Option<&str>) -> Result<&'a Device, LinkError> {
    if config.devices.is_empty() {
        return Err(LinkError::NotConfigured(
            "phone.json has no registered devices".to_string(),
        ));
    }
    if let Some(wanted) = wanted {
        return config
            .devices
            .iter()
            .find(|d| d.device_id == wanted || d.name.as_deref() == Some(wanted))
            .ok_or_else(|| {
                LinkError::Invalid(format!(
                    "unknown device '{wanted}'; registered: {}",
                    config
                        .devices
                        .iter()
                        .map(|d| d.label())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            });
    }
    Ok(config
        .devices
        .iter()
        .find(|d| d.default)
        .unwrap_or(&config.devices[0]))
}

fn endpoint_for(config: &PhoneConfig, device: &Device) -> Result<String, LinkError> {
    if let Ok(endpoint) = std::env::var("JOONS_LINK_ENDPOINT")
        && !endpoint.trim().is_empty()
    {
        return Ok(endpoint.trim().trim_end_matches('/').to_string());
    }
    if let Some(endpoint) = device.endpoints.first() {
        return Ok(endpoint.trim().trim_end_matches('/').to_string());
    }
    if let Some(endpoint) = &config.endpoint {
        return Ok(endpoint.trim().trim_end_matches('/').to_string());
    }
    Err(LinkError::NotConfigured(
        "no relay endpoint in phone.json and JOONS_LINK_ENDPOINT is unset".to_string(),
    ))
}

fn route_label() -> String {
    std::env::var("JOONS_LINK_ROUTE").unwrap_or_else(|_| "direct".to_string())
}

fn clamp_timeout(timeout_ms: Option<u64>) -> u64 {
    timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(1_000, MAX_TIMEOUT_MS)
}

fn http_client() -> Result<reqwest::Client, LinkError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| LinkError::Relay(format!("http client: {e}")))
}

async fn relay_post(
    client: &reqwest::Client,
    endpoint: &str,
    token: &str,
    body: &Value,
) -> Result<Value, LinkError> {
    let response = client
        .post(format!("{endpoint}/api/client"))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .map_err(|e| LinkError::Relay(format!("relay request failed at {endpoint}: {e}; action outcome unknown, verify before retrying")))?;
    let status = response.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(LinkError::Unauthorized(format!(
            "relay rejected the client token (HTTP {status}); reissue the connection file and phone.json together"
        )));
    }
    if !status.is_success() {
        return Err(LinkError::Relay(format!(
            "relay HTTP {status}; action outcome unknown, verify before retrying"
        )));
    }
    let value: Value = response
        .json()
        .await
        .map_err(|e| LinkError::Relay(format!("relay returned non-JSON (HTTP {status}): {e}; action outcome unknown, verify before retrying")))?;
    Ok(value)
}

/// Submit one action to the phone through the relay and poll for the result.
pub async fn call_phone(
    action: &str,
    params: Value,
    device: Option<&str>,
    timeout_ms: Option<u64>,
) -> LinkResult {
    let (_path, config) = load_config()?;
    let device = pick_device(&config, device)?;
    let token = device
        .token
        .as_deref()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            LinkError::NotConfigured(format!(
                "device {} has no client token in phone.json",
                device.label()
            ))
        })?;
    let endpoint = endpoint_for(&config, device)?;
    let timeout_ms = clamp_timeout(timeout_ms);
    let started = Instant::now();
    let request_id = format!(
        "joons-link-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let client = http_client()?;
    let deadline = tokio::time::Instant::from_std(started + Duration::from_millis(timeout_ms));
    let timed_out = || {
        LinkError::Relay(format!(
            "deadline of {timeout_ms} ms reached; action outcome unknown, verify before retrying"
        ))
    };
    let exchange = async {
        if tokio::time::Instant::now() >= deadline {
            return Err(timed_out());
        }
        let submitted = {
            let mut body = json!({
                "version": 1,
                "action": action,
                "device_id": device.device_id,
                "request_id": request_id,
                "target": {},
            });
            body["params"] = params;
            relay_post(&client, &endpoint, token, &body).await?
        };
        if submitted.get("completed").and_then(Value::as_bool) == Some(true) {
            return Ok(wrap_result(submitted, device, &endpoint, action, started));
        }
        let job_id = submitted
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                LinkError::Relay(format!(
                    "relay did not accept the job: {}",
                    submitted
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("no job_id")
                ))
            })?
            .to_string();
        loop {
            tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
            if tokio::time::Instant::now() >= deadline {
                return Err(timed_out());
            }
            let polled = relay_post(
                &client,
                &endpoint,
                token,
                &json!({
                    "version": 1,
                    "action": "job_result",
                    "device_id": device.device_id,
                    "job_id": job_id,
                }),
            )
            .await?;
            if polled.get("completed").and_then(Value::as_bool) == Some(true) {
                return Ok(wrap_result(polled, device, &endpoint, action, started));
            }
            if polled.get("ok").and_then(Value::as_bool) == Some(false) {
                let code = polled
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("RELAY_ERROR");
                if code == "RELAY_EXPIRED" {
                    return Err(LinkError::Offline(format!(
                        "job for action '{action}' expired at the relay before the phone answered; the phone is likely offline"
                    )));
                }
                return Err(LinkError::Relay(format!(
                    "relay error {code}: {}",
                    polled
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                )));
            }
        }
    };
    tokio::time::timeout_at(deadline, exchange)
        .await
        .map_err(|_| timed_out())?
}

fn wrap_result(
    mut value: Value,
    device: &Device,
    endpoint: &str,
    action: &str,
    started: Instant,
) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "link".to_string(),
            json!({
                "action": action,
                "device_id": device.device_id,
                "device_name": device.name,
                "endpoint": endpoint,
                "route": route_label(),
                "elapsed_ms": started.elapsed().as_millis() as u64,
            }),
        );
        normalize_unknown_action_error(object, action);
    }
    value
}

/// Phone handlers report unknown actions with different codes and fields.
/// Rewrite that class of failure to one shape and drop stale UI state.
fn normalize_unknown_action_error(object: &mut serde_json::Map<String, Value>, action: &str) {
    if object.get("ok").and_then(Value::as_bool) != Some(false) {
        return;
    }
    // Stale foreground-app names must not ride along on any phone error.
    object.remove("previous_package");
    if !is_unknown_action_error(object) {
        return;
    }
    let original_code = object
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let original_message = ["message", "error", "detail"].into_iter().find_map(|key| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    });
    let detail = original_message.unwrap_or_else(|| {
        if original_code.is_empty() {
            "phone reported an unknown or unsupported action".to_string()
        } else {
            original_code.clone()
        }
    });
    let link = object.get("link").cloned();
    object.clear();
    object.insert("ok".to_string(), json!(false));
    object.insert("code".to_string(), json!("ACTION_NOT_SUPPORTED"));
    object.insert(
        "message".to_string(),
        json!(format!("Unknown or unsupported action '{action}'.")),
    );
    object.insert("detail".to_string(), json!(detail));
    if !original_code.is_empty() {
        object.insert("original_code".to_string(), json!(original_code));
    }
    object.insert("action".to_string(), json!(action));
    if let Some(link) = link {
        object.insert("link".to_string(), link);
    }
}

fn is_unknown_action_error(object: &serde_json::Map<String, Value>) -> bool {
    let code = object.get("code").and_then(Value::as_str).unwrap_or("");
    if matches!(
        code,
        "ACTION_NOT_SUPPORTED" | "AGENT_ROUTE_NOT_FOUND" | "UI_BAD_ACTION"
    ) {
        return true;
    }
    ["message", "error", "detail"].into_iter().any(|key| {
        object
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(looks_like_unknown_action)
    })
}

fn looks_like_unknown_action(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("unknown action")
        || lower.contains("unsupported action")
        || lower.contains("action not supported")
        || text.contains("알 수 없는")
}

pub fn devices() -> LinkResult {
    let (path, config) = load_config()?;
    Ok(json!({
        "ok": true,
        "config_path": path.display().to_string(),
        "transport": config.transport,
        "route": route_label(),
        "devices": config.devices.iter().map(|d| json!({
            "device_id": d.device_id,
            "name": d.name,
            "default": d.default,
            "has_token": d.token.as_ref().is_some_and(|t| !t.is_empty()),
            "endpoints": d.endpoints,
        })).collect::<Vec<_>>(),
    }))
}

pub async fn status(device: Option<&str>, timeout_ms: Option<u64>) -> LinkResult {
    let probe_timeout = timeout_ms.unwrap_or(8_000);
    match call_phone("battery.status", json!({}), device, Some(probe_timeout)).await {
        Ok(mut value) => {
            if let Some(object) = value.as_object_mut() {
                object.insert("online".to_string(), json!(true));
                object.insert("module".to_string(), json!(MODULE));
                object.insert("build_commit".to_string(), json!(BUILD_COMMIT));
            }
            Ok(value)
        }
        Err(e) => Ok(json!({
            "ok": false,
            "online": false,
            "code": match e {
                LinkError::NotConfigured(_) => "NOT_CONFIGURED",
                LinkError::Unauthorized(_) => "UNAUTHORIZED",
                LinkError::Offline(_) => "OFFLINE",
                LinkError::Invalid(_) => "INVALID",
                LinkError::Relay(_) => "RELAY_ERROR",
            },
            "error": e.to_string(),
            "route": route_label(),
            "module": MODULE,
            "product": PRODUCT,
            "revision": REVISION,
            "schema_version": SCHEMA_VERSION,
            "build_commit": BUILD_COMMIT,
        })),
    }
}

fn relay_healthy(health: &Value) -> bool {
    health["reachable"] == true && matches!(health["http_status"].as_u64(), Some(200..=299))
}

pub async fn diagnose(device: Option<&str>) -> LinkResult {
    let (path, config) = match load_config() {
        Ok(pair) => pair,
        Err(e) => {
            return Ok(json!({
                "ok": false,
                "code": "NOT_CONFIGURED",
                "error": e.to_string(),
                "route": route_label(),
                "module": MODULE,
                "build_commit": BUILD_COMMIT,
            }));
        }
    };
    let device = pick_device(&config, device)?;
    let endpoint = endpoint_for(&config, device)?;
    let client = http_client()?;
    let health = match client
        .get(format!("{endpoint}/healthz"))
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status().as_u16();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            json!({"reachable": true, "http_status": status, "body": body})
        }
        Err(e) => json!({"reachable": false, "error": e.to_string()}),
    };
    Ok(json!({
        "ok": relay_healthy(&health),
        "config_path": path.display().to_string(),
        "transport": config.transport,
        "route": route_label(),
        "endpoint": endpoint,
        "device_id": device.device_id,
        "device_name": device.name,
        "has_token": device.token.as_ref().is_some_and(|t| !t.is_empty()),
        "relay_health": health,
        "module": MODULE,
        "build_commit": BUILD_COMMIT,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_requires_a_successful_http_response() {
        for status in [200, 204, 299, 300, 404, 500] {
            let health = json!({"reachable":true,"http_status":status});
            assert_eq!(relay_healthy(&health), status < 300);
        }
        assert!(!relay_healthy(
            &json!({"reachable":false,"error":"connection refused"})
        ));
        assert!(!relay_healthy(&json!({"reachable":true})));
    }

    fn sample_config() -> PhoneConfig {
        serde_json::from_value(json!({
            "endpoint": "https://example.invalid/mobile-relay",
            "transport": "outbound_https",
            "devices": [
                {"device_id": "android:a", "token": "t1", "name": "S25", "default": true,
                 "endpoints": ["https://relay.example/mobile-relay/"]},
                {"device_id": "android:b", "token": "t2", "name": "S21", "default": false}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn device_labels_preserve_empty_names_and_fall_back_only_when_missing() {
        let mut cfg = sample_config();
        cfg.devices[0].name = None;
        cfg.devices[1].name = Some(String::new());
        assert_eq!(pick_device(&cfg, None).unwrap().label(), "android:a");
        assert_eq!(pick_device(&cfg, Some("android:b")).unwrap().label(), "");
    }

    #[test]
    fn picks_default_and_named_devices() {
        let config = sample_config();
        assert_eq!(pick_device(&config, None).unwrap().device_id, "android:a");
        assert_eq!(
            pick_device(&config, Some("S21")).unwrap().device_id,
            "android:b"
        );
        assert!(pick_device(&config, Some("nope")).is_err());
    }

    #[test]
    fn endpoint_prefers_device_endpoint_and_trims_slash() {
        let config = sample_config();
        let device = pick_device(&config, None).unwrap();
        // JOONS_LINK_ENDPOINT is not set in the test environment.
        if std::env::var("JOONS_LINK_ENDPOINT").is_err() {
            assert_eq!(
                endpoint_for(&config, device).unwrap(),
                "https://relay.example/mobile-relay"
            );
        }
    }

    #[test]
    fn timeout_is_clamped() {
        assert_eq!(clamp_timeout(None), DEFAULT_TIMEOUT_MS);
        assert_eq!(clamp_timeout(Some(10)), 1_000);
        assert_eq!(clamp_timeout(Some(999_999)), MAX_TIMEOUT_MS);
    }

    fn wrap_phone(value: Value, action: &str) -> Value {
        let config = sample_config();
        let device = pick_device(&config, None).unwrap();
        wrap_result(
            value,
            device,
            "https://relay.example/mobile-relay",
            action,
            Instant::now(),
        )
    }

    fn assert_unknown_action_shape(value: &Value, action: &str, original_code: &str, detail: &str) {
        assert_eq!(value["ok"], false);
        assert_eq!(value["code"], "ACTION_NOT_SUPPORTED");
        assert_eq!(
            value["message"],
            format!("Unknown or unsupported action '{action}'.")
        );
        assert_eq!(value["detail"], detail);
        assert_eq!(value["original_code"], original_code);
        assert_eq!(value["action"], action);
        assert!(value.get("previous_package").is_none());
        assert!(value.get("link").is_some());
        let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "action",
                "code",
                "detail",
                "link",
                "message",
                "ok",
                "original_code"
            ]
        );
    }

    #[test]
    fn unknown_action_errors_share_one_shape_and_keep_original_detail() {
        let bt = wrap_phone(
            json!({
                "ok": false,
                "completed": true,
                "code": "ACTION_NOT_SUPPORTED",
                "message": "알 수 없는 블루투스 동작입니다."
            }),
            "bt.bogus2333",
        );
        assert_unknown_action_shape(
            &bt,
            "bt.bogus2333",
            "ACTION_NOT_SUPPORTED",
            "알 수 없는 블루투스 동작입니다.",
        );

        let music = wrap_phone(
            json!({
                "ok": false,
                "completed": true,
                "code": "AGENT_ROUTE_NOT_FOUND"
            }),
            "music.bogus2333",
        );
        assert_unknown_action_shape(
            &music,
            "music.bogus2333",
            "AGENT_ROUTE_NOT_FOUND",
            "AGENT_ROUTE_NOT_FOUND",
        );

        let ui = wrap_phone(
            json!({
                "ok": false,
                "completed": true,
                "code": "UI_BAD_ACTION",
                "message": "unknown action: ui.bogus2333",
                "previous_package": "com.example.staleapp"
            }),
            "ui.bogus2333",
        );
        assert_unknown_action_shape(
            &ui,
            "ui.bogus2333",
            "UI_BAD_ACTION",
            "unknown action: ui.bogus2333",
        );
        assert!(!ui.to_string().contains("com.example.staleapp"));
    }

    #[test]
    fn other_phone_errors_keep_their_code_and_drop_stale_package() {
        let value = wrap_phone(
            json!({
                "ok": false,
                "code": "PERMISSION_DENIED",
                "message": "notification access is off",
                "previous_package": "com.example.staleapp"
            }),
            "ui.status",
        );
        assert_eq!(value["code"], "PERMISSION_DENIED");
        assert_eq!(value["message"], "notification access is off");
        assert!(value.get("previous_package").is_none());
        assert!(value.get("original_code").is_none());
    }

    #[test]
    fn successful_phone_replies_are_not_rewritten() {
        let value = wrap_phone(
            json!({"ok": true, "playing": false, "previous_package": "com.example.player"}),
            "music.status",
        );
        assert_eq!(value["ok"], true);
        assert_eq!(value["playing"], false);
        assert_eq!(value["previous_package"], "com.example.player");
        assert!(value.get("code").is_none());
    }
}
