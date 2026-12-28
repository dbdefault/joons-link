# JOONS Link 261219

Maintainers: see the [standalone maintenance guide](MAINTENANCE.md).
First diagnostic: `joons-link devices` reads local configuration without
contacting the relay or phone; its output can contain private device metadata.

JOONS 3.0 link module. It connects JOONS 3.0 to the existing JOONS
phone app (APK unchanged): the phone polls an HTTPS relay, and this
Rust module submits one job to that relay and polls for the result,
returning the phone's answer unchanged except for unknown-action
failures, which are rewritten to one error shape. No ranking or
filtering of phone replies.

Direct connection is the default: the phone talks to the Seattle
relay and this module runs on Seattle, so BRAIN can be off. Pointing
`JOONS_LINK_ENDPOINT` at a BRAIN relay (and `JOONS_LINK_ROUTE=brain`)
is the fallback route. `route` is a configured label. Check `link.endpoint` on completed responses and inspect the error code and online status on failures. An error may omit the endpoint.

## Configuration

`phone.json` (same shape as JOONS 2.0) holds the registered phones:
`endpoint`, `transport`, and `devices[]` with `device_id`, `token`
(client token), `name`, `default`, and `endpoints[]`. The module
reads, in order: `$JOONS_LINK_CONFIG`, `%LOCALAPPDATA%\JOONS\phone.json`
(Windows), `~/.config/joons/phone.json`, `~/.joons/phone.json`,
`/etc/joons/phone.json`. Tokens are never printed or logged.

Environment overrides: `JOONS_LINK_CONFIG` (config path),
`JOONS_LINK_ENDPOINT` (relay endpoint, e.g. a BRAIN relay),
`JOONS_LINK_ROUTE` (route label reported in results, default
`direct`).

## Tools

Read-only: `link.status`, `link.diagnose`, `link.devices`,
`link.location` (location.get), `link.steps` (health.steps),
`link.notifications` (notification.list), `link.sms` (sms.search),
`link.calls` (call.history), `link.contacts` (contacts.list),
`link.files` (files.list), `link.file_read` (file.read),
`link.apps` (apps.list).

Approval required: `link.music` (music.*), `link.ui` (ui.*),
`link.transfer` (transfer.*), `link.bt` (bt.*), and `link.call`
(any phone app action). `params` pass through to the phone app
unchanged; `device` selects a registered phone by name or
device_id. Omission selects the default or the first registered device.
Use only the top-level fields listed for each tool. An unknown field
or a misspelled selector is rejected before any relay request. Put
action-specific fields inside `params`.
`timeout_ms` covers submission and polling, including response bodies
and waits (default 30000 for actions, 8000 for status, range 1000–110000).
A timeout leaves the action outcome unknown. Check the job before retrying.
Use the final relay endpoint directly because redirects are not followed.

Failures are explicit: `not_configured` (no phone.json, device or
token), `offline` (phone did not answer in time or the job
expired), `unauthorized` (relay rejected the client token), and
`relay_error`. A phone reply with `ok: false` is an error result.
Unknown or unsupported actions on `link.music`, `link.ui`,
`link.transfer`, `link.bt`, and `link.call` return `isError` with
`code` `ACTION_NOT_SUPPORTED`, a `message`, the original phone
`detail`, and `original_code`. Stale fields such as
`previous_package` are omitted.

## Run

```text
joons-link serve                       # MCP over stdio
joons-link status
joons-link diagnose
joons-link devices
joons-link call battery.status
joons-link call health.steps --params '{"date":"today"}'
```

## Develop

Rust edition 2024, MIT, English documentation. See
[STANDARD.md](STANDARD.md) and [AGENTS.md](AGENTS.md). HTTP uses
reqwest with rustls (verified library; the client token travels in
the Authorization header, never in argv or logs).

```text
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

## Mixed tool contracts

State-changing tools (`link.music`, `link.ui`, `link.transfer`,
`link.bt`, `link.call`) are declared `metadata_only` in
`module.json` with their exact `input_schema`; live annotations set
readOnlyHint false and destructiveHint true, and probes never invoke
them. Read-only tools answer `JOONS_CONTRACT_PROBE=1` with an
isolated probe response and contact neither relay nor phone. Run
`joons-developer check --server target/release/joons-link
--contract link.contract.json --module module.json` (append `.exe`
on Windows).
