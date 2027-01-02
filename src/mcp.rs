use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ErrorData, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ServerHandler, ServiceExt, transport::stdio};
use serde_json::{Map, Value, json};

use crate::tools::{self, LinkError};
use crate::{MODULE, REVISION};

struct ToolDef {
    name: &'static str,
    description: &'static str,
    read_only: bool,
    /// Fixed phone action, an action prefix ending in '.', or "*" for link.call.
    action: Option<&'static str>,
    default_action: Option<&'static str>,
}

const TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "link.status",
        description: "Check the phone using battery.status. online=true confirms a phone reply; online=false means the relay reported the job expired; online=null means the online state was not measured. Check ok, code and error. Use link.devices and specify device when multiple phones are registered. Without a marked default the first registered phone is selected.",
        read_only: true,
        action: None,
        default_action: None,
    },
    ToolDef {
        name: "link.diagnose",
        description: "Check configuration and relay health without contacting the phone. reachable indicates an HTTP response. Check ok for a 2xx health status.",
        read_only: true,
        action: None,
        default_action: None,
    },
    ToolDef {
        name: "link.devices",
        description: "List phones registered in phone.json (names and endpoints, never tokens).",
        read_only: true,
        action: None,
        default_action: None,
    },
    ToolDef {
        name: "link.location",
        description: "Get the phone location via the JOONS phone app (location.get).",
        read_only: true,
        action: Some("location.get"),
        default_action: None,
    },
    ToolDef {
        name: "link.steps",
        description: "Get today's step count from the phone (health.steps).",
        read_only: true,
        action: Some("health.steps"),
        default_action: None,
    },
    ToolDef {
        name: "link.notifications",
        description: "List phone notifications (notification.list).",
        read_only: true,
        action: Some("notification.list"),
        default_action: None,
    },
    ToolDef {
        name: "link.sms",
        description: "Search phone SMS messages (sms.search); params pass through unchanged.",
        read_only: true,
        action: Some("sms.search"),
        default_action: None,
    },
    ToolDef {
        name: "link.calls",
        description: "Read phone call history (call.history).",
        read_only: true,
        action: Some("call.history"),
        default_action: None,
    },
    ToolDef {
        name: "link.contacts",
        description: "List phone contacts (contacts.list).",
        read_only: true,
        action: Some("contacts.list"),
        default_action: None,
    },
    ToolDef {
        name: "link.files",
        description: "List files on the phone (files.list); params pass through unchanged.",
        read_only: true,
        action: Some("files.list"),
        default_action: None,
    },
    ToolDef {
        name: "link.file_read",
        description: "Read one file from the phone (file.read); params pass through unchanged.",
        read_only: true,
        action: Some("file.read"),
        default_action: None,
    },
    ToolDef {
        name: "link.apps",
        description: "List apps installed on the phone (apps.list).",
        read_only: true,
        action: Some("apps.list"),
        default_action: None,
    },
    ToolDef {
        name: "link.music",
        description: "Control phone music (music.* action); params pass through unchanged. Requires user approval.",
        read_only: false,
        action: Some("music."),
        default_action: Some("music.status"),
    },
    ToolDef {
        name: "link.ui",
        description: "Drive the phone UI (ui.* action); params pass through unchanged. Requires user approval.",
        read_only: false,
        action: Some("ui."),
        default_action: Some("ui.status"),
    },
    ToolDef {
        name: "link.transfer",
        description: "Phone file transfer (transfer.* action); params pass through unchanged. Requires user approval.",
        read_only: false,
        action: Some("transfer."),
        default_action: Some("transfer.describe"),
    },
    ToolDef {
        name: "link.bt",
        description: "Phone Bluetooth (bt.* action); params pass through unchanged. Requires user approval.",
        read_only: false,
        action: Some("bt."),
        default_action: Some("bt.status"),
    },
    ToolDef {
        name: "link.call",
        description: "Submit any JOONS phone app action through the relay; params pass through unchanged. Requires user approval.",
        read_only: false,
        action: Some("*"),
        default_action: None,
    },
];

fn schema_for(def: &ToolDef) -> Arc<Map<String, Value>> {
    let mut properties = Map::new();
    let mut required: Vec<&str> = Vec::new();
    if def.name != "link.devices" {
        properties.insert(
            "device".to_string(),
            json!({"type": "string", "description": "Registered name or device_id. Omission selects the first marked default, otherwise the first registered device. Specify device explicitly when multiple phones are registered."}),
        );
    }
    if def.action.is_some() {
        properties.insert(
            "params".to_string(),
            json!({"type": "object", "description": "Action parameters, passed to the phone app unchanged"}),
        );
        properties.insert(
            "timeout_ms".to_string(),
            json!({"type": "integer", "description": "Submit and poll budget in ms (default 30000, clamped to 1000-110000). A timeout leaves the outcome unknown. Verify before retrying."}),
        );
    }
    if def.name == "link.status" {
        properties.insert(
            "timeout_ms".to_string(),
            json!({"type": "integer", "description": "Status budget in ms (default 8000, clamped to 1000-110000). A timeout does not prove the phone is offline."}),
        );
    }
    match def.action {
        Some("*") => {
            properties.insert(
                "action".to_string(),
                json!({"type": "string", "description": "Phone app action name, e.g. battery.status"}),
            );
            required.push("action");
        }
        Some(prefix) if prefix.ends_with('.') => {
            properties.insert(
                "action".to_string(),
                json!({"type": "string", "description": "Phone app action name with the matching prefix"}),
            );
        }
        _ => {}
    }
    let value = json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    });
    Arc::new(value.as_object().unwrap().clone())
}

fn probe_response(tool: &str) -> Option<Value> {
    // Isolated contract probe: never contact the relay or the phone.
    if std::env::var("JOONS_CONTRACT_PROBE").as_deref() == Ok("1") {
        Some(json!({"ok": true, "probe": true, "tool": tool,
            "note": "isolated contract probe; no relay or phone contacted"}))
    } else {
        None
    }
}

fn annotations(read_only: bool) -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(read_only)
        .destructive(!read_only)
        .idempotent(read_only)
        .open_world(true)
}

#[derive(Clone, Default)]
pub struct LinkServer;

impl LinkServer {
    fn tools(&self) -> Vec<Tool> {
        TOOLS
            .iter()
            .map(|def| {
                let mut tool = Tool::new(def.name, def.description, schema_for(def));
                tool.annotations = Some(annotations(def.read_only));
                tool
            })
            .collect()
    }
}

fn opt_str<'a>(args: &'a Map<String, Value>, name: &str) -> Result<Option<&'a str>, ErrorData> {
    args.get(name)
        .map(|v| {
            v.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| {
                ErrorData::invalid_params(format!("expected a nonempty string for '{name}'"), None)
            })
        })
        .transpose()
}

fn opt_timeout(args: &Map<String, Value>) -> Result<Option<u64>, ErrorData> {
    match args.get("timeout_ms") {
        None => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            ErrorData::invalid_params(
                "timeout_ms must be a non-negative integer".to_string(),
                None,
            )
        }),
    }
}

fn map_err(e: LinkError) -> ErrorData {
    match e {
        LinkError::Invalid(m) => ErrorData::invalid_params(m, None),
        ref timeout @ LinkError::Timeout {
            ref request_id,
            ref job_id,
            ..
        } => ErrorData::internal_error(
            timeout.to_string(),
            Some(json!({
                "request_id": request_id,
                "job_id": job_id,
                "outcome": "unconfirmed",
                "retry_automatically": false,
            })),
        ),
        other => ErrorData::internal_error(other.to_string(), None),
    }
}

impl ServerHandler for LinkServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("joons-link", REVISION).with_title(MODULE))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let def = TOOLS
            .iter()
            .find(|d| d.name == request.name.as_ref())
            .ok_or_else(|| {
                ErrorData::invalid_params(format!("unknown tool '{}'", request.name), None)
            })?;
        let schema = schema_for(def);
        if args
            .keys()
            .any(|key| schema["properties"].get(key).is_none())
        {
            return Err(ErrorData::invalid_params("unsupported argument", None));
        }
        if def.read_only
            && let Some(probe) = probe_response(def.name)
        {
            return Ok(CallToolResult::structured(probe).into());
        }
        let device = opt_str(&args, "device")?;
        let timeout_ms = opt_timeout(&args)?;
        let value = match def.name {
            "link.status" => tools::status(device, timeout_ms).await,
            "link.diagnose" => tools::diagnose(device).await,
            "link.devices" => tools::devices(),
            _ => {
                let action = resolve_action(def, &args)?;
                let mut params = args.get("params").cloned().unwrap_or_else(|| json!({}));
                if !params.is_object() {
                    return Err(ErrorData::invalid_params(
                        "params must be an object".to_string(),
                        None,
                    ));
                }
                if def.name == "link.steps" && params.as_object().is_some_and(|o| o.is_empty()) {
                    params = json!({"date": "today"});
                }
                tools::call_phone(&action, params, device, timeout_ms).await
            }
        }
        .map_err(map_err)?;
        // A phone-side failure (ok:false in the phone reply) is an error
        // result, not a success; status/diagnose/devices report instead.
        let phone_failed =
            def.action.is_some() && value.get("ok").and_then(Value::as_bool) == Some(false);
        let mut result = CallToolResult::structured(value);
        if phone_failed {
            result.is_error = Some(true);
        }
        Ok(result.into())
    }
}

pub(crate) const ACTION_FORMAT: &str =
    "action must not contain whitespace, controls or empty dot-separated segments.";

pub(crate) fn validate_action(action: &str) -> Result<(), ErrorData> {
    if action.is_empty()
        || action.chars().any(|c| c.is_whitespace() || c.is_control())
        || action.starts_with('.')
        || action.ends_with('.')
        || action.contains("..")
    {
        return Err(ErrorData::invalid_params(ACTION_FORMAT.to_string(), None));
    }
    Ok(())
}

fn resolve_action(def: &ToolDef, args: &Map<String, Value>) -> Result<String, ErrorData> {
    match def.action {
        Some("*") => {
            let action = opt_str(args, "action")?.ok_or_else(|| {
                ErrorData::invalid_params("missing string argument 'action'".to_string(), None)
            })?;
            validate_action(action)?;
            Ok(action.to_string())
        }
        Some(prefix) if prefix.ends_with('.') => {
            let action = match opt_str(args, "action")? {
                Some(action) => action.to_string(),
                None => def.default_action.unwrap_or_default().to_string(),
            };
            validate_action(&action)?;
            if action.starts_with(prefix) && action.len() > prefix.len() {
                Ok(action)
            } else {
                Err(ErrorData::invalid_params(
                    format!("action for {} must start with '{prefix}'", def.name),
                    None,
                ))
            }
        }
        Some(fixed) => Ok(fixed.to_string()),
        None => Err(ErrorData::internal_error(
            format!("tool {} has no phone action", def.name),
            None,
        )),
    }
}

pub async fn serve_stdio() -> Result<(), Box<dyn std::error::Error>> {
    let server = LinkServer;
    server.serve(stdio()).await?.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod input_tests {
    use super::*;
    #[test]
    fn malformed_device_never_selects_default() {
        assert_eq!(opt_str(&Map::new(), "device").unwrap(), None);
        for v in [Value::Null, json!(" "), json!(1), json!(false)] {
            let m = Map::from_iter([("device".into(), v)]);
            assert!(opt_str(&m, "device").is_err());
        }
        assert_eq!(
            opt_str(
                &Map::from_iter([("device".into(), json!("fixture"))]),
                "device"
            )
            .unwrap(),
            Some("fixture")
        );
    }
    #[test]
    fn bad_action_is_not_a_default() {
        for tool in TOOLS
            .iter()
            .filter(|t| t.action.is_some_and(|a| a.ends_with('.')))
        {
            for v in [Value::Null, json!(""), json!(5)] {
                assert!(resolve_action(tool, &Map::from_iter([("action".into(), v)])).is_err());
            }
            if let Some(action) = tool.default_action {
                assert_eq!(resolve_action(tool, &Map::new()).unwrap(), action);
            }
        }
    }
    fn action_tool(name: &str) -> &'static ToolDef {
        TOOLS.iter().find(|t| t.name == name).unwrap()
    }
    fn with_action(action: Value) -> Map<String, Value> {
        Map::from_iter([("action".into(), action)])
    }
    #[test]
    fn call_rejects_malformed_actions_before_relay() {
        let call = action_tool("link.call");
        for action in [
            " battery.status",
            "battery.status ",
            "battery\u{9}.status",
            "battery\n.status",
            "battery\u{7}.status",
            "battery..status",
            "battery.status.",
            ".battery.status",
            "battery .status",
        ] {
            let err = resolve_action(call, &with_action(json!(action))).unwrap_err();
            assert_eq!(format!("{}", err.message), ACTION_FORMAT, "{action:?}");
        }
        assert_eq!(
            resolve_action(call, &with_action(json!("battery.status"))).unwrap(),
            "battery.status"
        );
    }
    #[test]
    fn prefix_tools_share_the_action_format_rule() {
        for (name, action) in [
            ("link.bt", "bt..status"),
            ("link.music", "music.status "),
            ("link.transfer", "transfer.\tdescribe"),
            ("link.ui", "ui.status."),
            ("link.ui", "ui..status"),
        ] {
            let tool = action_tool(name);
            let err = resolve_action(tool, &with_action(json!(action))).unwrap_err();
            assert_eq!(
                format!("{}", err.message),
                ACTION_FORMAT,
                "{name} {action:?}"
            );
        }
        let err = resolve_action(action_tool("link.bt"), &with_action(json!("music.status")))
            .unwrap_err();
        assert_eq!(
            format!("{}", err.message),
            "action for link.bt must start with 'bt.'"
        );
        for tool in TOOLS
            .iter()
            .filter(|t| t.action.is_some_and(|a| a.ends_with('.')))
        {
            let valid = tool.default_action.unwrap();
            assert_eq!(
                resolve_action(tool, &with_action(json!(valid))).unwrap(),
                valid
            );
        }
    }

    #[test]
    fn timeout_errors_preserve_request_and_job_ids_in_error_data() {
        let with_job = map_err(LinkError::Timeout {
            relay_responded: true,
            reason: "deadline of 5000 ms reached".into(),
            request_id: "req-1".into(),
            job_id: Some("job-42".into()),
        });
        assert!(with_job.message.starts_with("device_offline_or_unresponsive: "));
        let data = with_job.data.expect("timeout error must include data");
        assert_eq!(data["request_id"], json!("req-1"));
        assert_eq!(data["job_id"], json!("job-42"));
        assert_eq!(data["outcome"], json!("unconfirmed"));
        assert_eq!(data["retry_automatically"], json!(false));

        let without_job = map_err(LinkError::Timeout {
            relay_responded: false,
            reason: "deadline of 5000 ms reached".into(),
            request_id: "req-2".into(),
            job_id: None,
        });
        assert!(without_job.message.starts_with("relay_unreachable: "));
        let data = without_job.data.expect("timeout error must include data");
        assert_eq!(data["request_id"], json!("req-2"));
        assert_eq!(data["job_id"], Value::Null);
        assert_eq!(data["outcome"], json!("unconfirmed"));
        assert_eq!(data["retry_automatically"], json!(false));
    }
}
