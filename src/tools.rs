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
    #[error("relay_unreachable: {0}")]
    RelayUnreachable(String),
    #[error("device_offline_or_unresponsive: {0}")]
    DeviceUnresponsive(String),
    #[error("{}: {reason}", if *relay_responded { "device_offline_or_unresponsive" } else { "relay_unreachable" })]
    Timeout {
        relay_responded: bool,
        reason: String,
        request_id: String,
        job_id: Option<String>,
    },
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
            let text = std::fs::read_to_string(path)
                .map_err(|_| LinkError::NotConfigured("cannot read phone.json".into()))?;
            let config: PhoneConfig = serde_json::from_str(&text)
                .map_err(|_| LinkError::NotConfigured("cannot parse phone.json".into()))?;
            return Ok((path.clone(), config));
        }
    }
    Err(LinkError::NotConfigured(
        "no phone.json found; set JOONS_LINK_CONFIG".into(),
    ))
}

fn pick_device<'a>(config: &'a PhoneConfig, wanted: Option<&str>) -> Result<&'a Device, LinkError> {
    if config.devices.is_empty() {
        return Err(LinkError::NotConfigured(
            "phone.json has no registered devices".to_string(),
        ));
    }
    if let Some(wanted) = wanted {
        if wanted.trim().is_empty() || wanted.chars().any(char::is_control) {
            return Err(LinkError::Invalid("invalid device".into()));
        }
        return config
            .devices
            .iter()
            .find(|d| d.device_id == wanted || d.label() == wanted)
            .ok_or_else(|| LinkError::Invalid("unknown device; check link.devices".into()));
    }
    Ok(config
        .devices
        .iter()
        .find(|d| d.default)
        .unwrap_or(&config.devices[0]))
}

fn validated_endpoint(endpoint: &str) -> Result<String, LinkError> {
    let invalid = || {
        LinkError::NotConfigured(
            "invalid relay URL; use HTTPS or loopback/LAN/Tailscale HTTP without credentials, query or fragment"
                .into(),
        )
    };
    let url = reqwest::Url::parse(endpoint).map_err(|_| invalid())?;
    let allow_http = url.host_str() == Some("localhost")
        || url.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| match ip {
                    std::net::IpAddr::V4(v4) => {
                        v4.is_loopback()
                            || v4.is_private()
                            || matches!(v4.octets(), [100, 64..=127, _, _])
                    }
                    std::net::IpAddr::V6(v6) => v6.is_loopback(),
                })
        });
    if !(url.scheme() == "https" || url.scheme() == "http" && allow_http)
        || !endpoint
            .split_once("://")
            .is_some_and(|(_, rest)| !rest.starts_with('/'))
        || endpoint.contains('\\')
        || endpoint
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
    {
        return Err(invalid());
    }
    Ok(endpoint.to_string())
}

fn endpoint_for(config: &PhoneConfig, device: &Device) -> Result<String, LinkError> {
    if let Ok(endpoint) = std::env::var("JOONS_LINK_ENDPOINT") {
        let endpoint = endpoint.trim().trim_end_matches('/');
        if !endpoint.is_empty() {
            return validated_endpoint(endpoint);
        }
    }
    if let Some(endpoint) = device
        .endpoints
        .iter()
        .chain(config.endpoint.iter())
        .map(|endpoint| endpoint.trim().trim_end_matches('/'))
        .find(|endpoint| !endpoint.is_empty())
    {
        return validated_endpoint(endpoint);
    }
    Err(LinkError::NotConfigured(
        "no relay endpoint configured in phone.json and JOONS_LINK_ENDPOINT is unset or empty"
            .to_string(),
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
        .map_err(|_| LinkError::Relay("cannot initialize HTTP client".into()))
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
        .map_err(|_| {
            LinkError::RelayUnreachable(
                "relay request failed; action outcome unknown, verify before retrying".into(),
            )
        })?;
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
    let value: Value = response.json().await.map_err(|_| {
        LinkError::Relay(format!(
            "invalid relay response (HTTP {status}); action outcome unknown, verify before retrying"
        ))
    })?;
    Ok(value)
}

/// Submit one action to the phone through the relay and poll for the result.
pub async fn call_phone(
    action: &str,
    params: Value,
    device: Option<&str>,
    timeout_ms: Option<u64>,
) -> LinkResult {
    crate::mcp::validate_action(action)
        .map_err(|_| LinkError::Invalid(crate::mcp::ACTION_FORMAT.into()))?;
    if !params.is_object() {
        return Err(LinkError::Invalid("params must be an object".into()));
    }
    let (_path, config) = load_config()?;
    let device = pick_device(&config, device)?;
    let token = device
        .token
        .as_deref()
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| LinkError::NotConfigured("missing or invalid client token".into()))?;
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
    let mut relay_responded = false;
    let mut accepted_job_id: Option<String> = None;
    enum CallFailure {
        Link(LinkError),
        Deadline,
    }
    let exchange = async {
        if tokio::time::Instant::now() >= deadline {
            return Err(CallFailure::Deadline);
        }
        let submitted = relay_post(
            &client,
            &endpoint,
            token,
            &json!({
                "version": 1,
                "action": action,
                "device_id": device.device_id,
                "request_id": request_id,
                "target": {},
                "params": params,
            }),
        )
        .await
        .map_err(CallFailure::Link)?;
        relay_responded = true;
        if submitted.get("completed").and_then(Value::as_bool) == Some(true) {
            return Ok(wrap_result(submitted, device, &endpoint, action, started));
        }
        let job_id = submitted
            .get("job_id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty() && submitted["ok"] != false)
            .ok_or_else(|| {
                CallFailure::Link(LinkError::Relay(
                    "relay did not accept the job; verify before retrying".into(),
                ))
            })?
            .to_string();
        accepted_job_id = Some(job_id.clone());
        loop {
            tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
            if tokio::time::Instant::now() >= deadline {
                return Err(CallFailure::Deadline);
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
            .await
            .map_err(CallFailure::Link)?;
            if polled.get("completed").and_then(Value::as_bool) == Some(true) {
                return Ok(wrap_result(polled, device, &endpoint, action, started));
            }
            if polled.get("ok").and_then(Value::as_bool) == Some(false) {
                let code = polled
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("RELAY_ERROR");
                if code == "RELAY_EXPIRED" {
                    return Err(CallFailure::Link(LinkError::Offline(
                        "job expired at the relay before the phone answered".into(),
                    )));
                }
                return Err(CallFailure::Link(LinkError::Relay(
                    "relay rejected polling; action outcome unknown, verify before retrying".into(),
                )));
            }
        }
    };
    match tokio::time::timeout_at(deadline, exchange).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(CallFailure::Link(error))) => Err(error),
        Ok(Err(CallFailure::Deadline)) | Err(_) => {
            let healthy = relay_responded
                || relay_healthy(
                    &probe_relay_health(&client, &endpoint, Duration::from_secs(2)).await,
                );
            Err(timeout_with_context(
                healthy,
                timeout_ms,
                request_id,
                accepted_job_id,
            ))
        }
    }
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
    }
    value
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
            "endpoints": d.endpoints.iter().filter_map(|e| validated_endpoint(e.trim()).ok()).collect::<Vec<_>>(),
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
        Err(e) => Ok(status_error(&e)),
    }
}

fn status_error(error: &LinkError) -> Value {
    let online = match error {
        LinkError::Offline(_) => json!(false),
        _ => Value::Null,
    };
    json!({
        "ok": false,
        "online": online,
        "code": status_code(error),
        "error": error.to_string(),
        "route": route_label(),
        "module": MODULE,
        "product": PRODUCT,
        "revision": REVISION,
        "schema_version": SCHEMA_VERSION,
        "build_commit": BUILD_COMMIT,
    })
}

fn status_code(error: &LinkError) -> &'static str {
    match error {
        LinkError::NotConfigured(_) => "NOT_CONFIGURED",
        LinkError::Unauthorized(_) => "UNAUTHORIZED",
        LinkError::Offline(_) => "OFFLINE",
        LinkError::Invalid(_) => "INVALID",
        LinkError::Relay(_) => "RELAY_ERROR",
        LinkError::RelayUnreachable(_) => "RELAY_UNREACHABLE",
        LinkError::DeviceUnresponsive(_) => "DEVICE_OFFLINE_OR_UNRESPONSIVE",
        LinkError::Timeout {
            relay_responded: true,
            ..
        } => "DEVICE_OFFLINE_OR_UNRESPONSIVE",
        LinkError::Timeout {
            relay_responded: false,
            ..
        } => "RELAY_UNREACHABLE",
    }
}

fn relay_healthy(health: &Value) -> bool {
    health["reachable"] == true && matches!(health["http_status"].as_u64(), Some(200..=299))
}

fn timeout_classification(relay_responded: bool, timeout_ms: u64) -> LinkError {
    if relay_responded {
        LinkError::DeviceUnresponsive(format!(
            "deadline of {timeout_ms} ms reached; relay answered but the phone did not answer in time; action outcome unknown, verify before retrying"
        ))
    } else {
        LinkError::RelayUnreachable(format!(
            "deadline of {timeout_ms} ms reached without a relay response; action outcome unknown, verify before retrying"
        ))
    }
}

fn timeout_with_context(
    relay_responded: bool,
    timeout_ms: u64,
    request_id: String,
    job_id: Option<String>,
) -> LinkError {
    let reason = if relay_responded {
        format!(
            "deadline of {timeout_ms} ms reached; relay answered but the phone did not answer in time; action outcome unknown, verify before retrying"
        )
    } else {
        format!(
            "deadline of {timeout_ms} ms reached without a relay response; action outcome unknown, verify before retrying"
        )
    };
    LinkError::Timeout {
        relay_responded,
        reason,
        request_id,
        job_id,
    }
}

async fn probe_relay_health(client: &reqwest::Client, endpoint: &str, timeout: Duration) -> Value {
    match client
        .get(format!("{endpoint}/healthz"))
        .timeout(timeout)
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status().as_u16();
            let body: Value = if response.status().is_success() {
                response.json().await.unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            json!({"reachable": true, "http_status": status, "body": body})
        }
        Err(_) => json!({"reachable": false, "error": "relay health request failed"}),
    }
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
    let health = probe_relay_health(&client, &endpoint, Duration::from_secs(10)).await;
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
        let error = pick_device(&config, Some("unknown"))
            .unwrap_err()
            .to_string();
        assert!(!error.contains("S21"));
    }

    #[test]
    fn http_relay_is_limited_to_loopback_lan_and_shared_addresses() {
        for host in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "100.127.255.255",
        ] {
            assert!(
                validated_endpoint(&format!("http://{host}")).is_ok(),
                "{host}"
            );
        }
        for url in [
            "http://172.32.0.1",
            "http://100.63.255.255",
            "http://100.128.0.0",
            "http://example.org",
            "ftp://10.0.0.1",
        ] {
            assert!(validated_endpoint(url).is_err(), "{url}");
        }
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
    fn blank_endpoints_are_not_valid_configuration() {
        if std::env::var("JOONS_LINK_ENDPOINT").is_ok() {
            return;
        }
        let mut config = sample_config();
        config.devices[0].endpoints = vec!["  ".to_string(), "/".to_string()];
        config.endpoint = Some(" / ".to_string());
        let device = pick_device(&config, None).unwrap();
        let error = endpoint_for(&config, device).unwrap_err();
        assert!(matches!(error, LinkError::NotConfigured(_)));
        assert_eq!(status_code(&error), "NOT_CONFIGURED");

        let mut empty = sample_config();
        empty.devices.clear();
        let error = pick_device(&empty, None).unwrap_err();
        assert!(matches!(error, LinkError::NotConfigured(_)));
        assert_eq!(status_code(&error), "NOT_CONFIGURED");
    }

    #[test]
    fn blank_endpoints_fall_back_to_valid_ones() {
        if std::env::var("JOONS_LINK_ENDPOINT").is_ok() {
            return;
        }
        let mut config = sample_config();
        config.devices[0].endpoints = vec![String::new(), " /".to_string()];
        let device = pick_device(&config, None).unwrap();
        assert_eq!(
            endpoint_for(&config, device).unwrap(),
            "https://example.invalid/mobile-relay"
        );

        let mut config = sample_config();
        config.devices[0].endpoints = vec![
            String::new(),
            "https://relay.example/mobile-relay/".to_string(),
        ];
        let device = pick_device(&config, None).unwrap();
        assert_eq!(
            endpoint_for(&config, device).unwrap(),
            "https://relay.example/mobile-relay"
        );
    }

    #[test]
    fn status_errors_only_report_false_online_when_offline_is_known() {
        for error in [
            LinkError::NotConfigured("missing config".to_string()),
            LinkError::Invalid("unknown device".to_string()),
            LinkError::Unauthorized("rejected token".to_string()),
            LinkError::Relay("relay error".to_string()),
            LinkError::RelayUnreachable("relay unreachable".to_string()),
            LinkError::DeviceUnresponsive("deadline reached".to_string()),
        ] {
            let value = status_error(&error);
            assert_eq!(value["ok"], json!(false));
            assert_eq!(value["online"], Value::Null, "{error}");
            assert_eq!(value["code"], status_code(&error));
        }
        let offline = status_error(&LinkError::Offline("job expired".to_string()));
        assert_eq!(offline["ok"], json!(false));
        assert_eq!(offline["online"], json!(false));
        assert_eq!(offline["code"], json!("OFFLINE"));
    }

    #[test]
    fn timeout_is_clamped() {
        assert_eq!(clamp_timeout(None), DEFAULT_TIMEOUT_MS);
        assert_eq!(clamp_timeout(Some(10)), 1_000);
        assert_eq!(clamp_timeout(Some(999_999)), MAX_TIMEOUT_MS);
    }

    #[test]
    fn timeout_health_check_separates_relay_outage_from_unresponsive_phone() {
        let healthy = json!({"reachable": true, "http_status": 200});
        let error = timeout_classification(relay_healthy(&healthy), 8_000);
        assert_eq!(status_code(&error), "DEVICE_OFFLINE_OR_UNRESPONSIVE");
        let message = error.to_string();
        assert!(message.starts_with("device_offline_or_unresponsive: "));
        assert!(message.contains("8000 ms"));
        assert!(message.contains("relay") && message.contains("answered"));

        for health in [
            json!({"reachable": false, "error": "connection refused"}),
            json!({"reachable": true, "http_status": 503}),
            json!({"reachable": true}),
        ] {
            let error = timeout_classification(relay_healthy(&health), 8_000);
            assert_eq!(status_code(&error), "RELAY_UNREACHABLE");
            let message = error.to_string();
            assert!(message.starts_with("relay_unreachable: "));
            assert!(message.contains("8000 ms"));
        }
    }
}
