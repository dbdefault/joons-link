# JOONS Link: AI maintainer guide

## Scope and first diagnostic

Run `joons-link devices` only where local configuration may be read. It does
not contact a relay or phone, but prints device names, IDs, endpoints and
configuration path: redact before sharing. A missing configuration is a
useful result, not evidence of an offline phone. See [README](README.md),
[AGENTS](AGENTS.md), and [STANDARD](STANDARD.md).

## Architecture and dependencies

[`src/main.rs`](src/main.rs) implements the CLI; [`src/mcp.rs`](src/mcp.rs)
defines MCP tools and dispatch; [`src/tools.rs`](src/tools.rs) loads config,
selects a device and endpoint, submits and polls jobs. This Rust client is
not the phone app, relay server, or local adb wrapper. The existing phone app
polls the relay; the client sends a job to `/api/client`, then polls
`job_result` at 600 ms intervals. Phone payload is retained, while
`wrap_result` adds or replaces its `link` metadata. An immediate completed
submission can bypass polling. [`module.json`](module.json) and
[`link.contract.json`](link.contract.json) define integration metadata;
compare with the source before assuming compatibility.

[`Cargo.toml`](Cargo.toml) specifies edition 2024, Tokio, clap, serde, rmcp
3.16.0, and reqwest 0.12 with rustls. The separately operated phone app and
relay must implement the matching protocol; a built client does not prove
either is available. The project targets Windows and Linux x86_64.

## Configuration and routing

`JOONS_LINK_CONFIG` when nonempty is the sole candidate; otherwise the first
existing file is selected from `%LOCALAPPDATA%\JOONS\phone.json` when that
variable exists, `$HOME/.config/joons/phone.json`, `$HOME/.joons/phone.json`,
then `/etc/joons/phone.json`. A malformed first existing file fails rather than
falling through. Configuration contains optional `endpoint` and `transport`
and `devices[]` entries with required `device_id`, optional `token`, `name`,
`default`, and `endpoints[]`. No credentials or real identifiers belong in
examples, issues or commits.

An explicit `device` matches name or ID; otherwise the first default or first
entry is selected. Endpoint precedence is nonempty `JOONS_LINK_ENDPOINT`,
first device endpoint, then config endpoint; trailing slashes are removed.
`JOONS_LINK_ROUTE` is a reporting label, default `direct`, not an automatic
failover mechanism. The README's direct and fallback descriptions are
deployment conventions, not hardcoded addresses.

## Inventory and inputs

The authoritative mapping is `TOOLS`, `schema_for`, and `resolve_action` in
[`src/mcp.rs`](src/mcp.rs). Inputs are JSON objects with no additional
properties. `device` is optional except on `link.devices`, which accepts no
properties. `link.status` additionally accepts `timeout_ms`; `link.diagnose`
does not. Action tools accept `params` object and `timeout_ms`; their parameters
are interpreted by the phone app, not validated for action-specific meaning
here. Empty `link.steps` params become `{"date":"today"}`.

| MCP tool | Phone action / behavior | Classification |
|---|---|---|
| `link.devices` | local registered devices; token presence only | read-only |
| `link.diagnose` | config plus relay `/healthz` GET; no phone job | read-only |
| `link.status` | `battery.status` phone job | read-only |
| `link.location` / `link.steps` | `location.get` / `health.steps` | read-only |
| `link.notifications` / `link.sms` | `notification.list` / `sms.search` | read-only |
| `link.calls` / `link.contacts` | `call.history` / `contacts.list` | read-only |
| `link.files` / `link.file_read` / `link.apps` | `files.list` / `file.read` / `apps.list` | read-only |
| `link.music` / `link.ui` | `music.*` / `ui.*`, defaults `music.status` / `ui.status` | approval |
| `link.transfer` / `link.bt` | `transfer.*` / `bt.*`, defaults `transfer.describe` / `bt.status` | approval |
| `link.call` | any nonempty `action` | approval |

The prefix tools accept an optional `action` with the specified prefix;
`link.call` requires `action`. These five are marked destructive and
metadata-only in the manifest, but there is no `confirm` parameter or
in-process approval gate: the calling client/operator must enforce consent.
The CLI `call` likewise takes any action without an approval flag. Read-only
classification does not make location, messages, contacts or files public.

### Dependency and platform map

There is no external executable per Link tool. `link.devices` depends on a
readable host configuration; `link.diagnose` additionally depends on DNS,
network/TLS and the configured relay health endpoint. `link.status` and every
phone action tool in the inventory depend on that configuration, an
authenticated compatible relay and a compatible polling phone app. Each
action further depends on the phone-side capability and permissions for the
requested data or operation; Link does not establish those capabilities.
The host binary targets Windows and Linux x86_64, with Windows `LOCALAPPDATA`
and Linux `$HOME`/`/etc` conventions as described above. The phone app and
relay run separately, and their platform support cannot be inferred from the
client's host targets.

## CLI, MCP and synthetic checks

`joons-link serve` speaks MCP over stdio; logs go to stderr. `joons-link
diagnose` contacts the configured relay; `joons-link status` submits an actual
battery job. Do not run either against a real deployment without authorization.
For an isolated MCP example, start the server with
`JOONS_CONTRACT_PROBE=1` and call `link.status` with `{}`. It returns
`probe: true` without contacting relay or phone; this is not a connectivity
test. Probe mode intercepts read-only MCP calls only, not CLI or mutating
tools. An illustrative CLI action is `joons-link call battery.status
--params '{}'`; this is a real phone job, not a synthetic test, and requires
authorization. Windows shell quoting of JSON may differ.

Action results preserve the phone reply with added `link` action, device,
endpoint, route and elapsed metadata. A phone reply with `ok: false` is an MCP
error result for action tools. `status` instead converts many errors to
structured `ok: false` with a code; CLI exit success can therefore accompany
an offline status. For `diagnose`, reachable means the relay answered HTTP.
Only 2xx yields ok. The response can include the health body. No phone job
is sent by this check. Redirects are not followed. For phone requests,
the same deadline covers submission, response bodies, sleeps and polling.
A local deadline produces `DEVICE_OFFLINE_OR_UNRESPONSIVE` when the relay is healthy and
`RELAY_UNREACHABLE` when relay health is unreachable or not 2xx, in both
cases with an unknown action outcome. `link.status` has no `OFFLINE` on a
timeout. Verify job state before any manual retry.

### Synthetic fixture and source-derived responses

The following fixture is illustrative JSON only; it is not a working
connection and must not be pointed at a real service. It follows the shape
used by `sample_config` in [`src/tools.rs`](src/tools.rs), with invented
non-secret values:

```json
{
  "endpoint": "https://example.invalid/relay",
  "transport": "outbound_https",
  "devices": [
    {"device_id": "fixture-device", "name": "fixture-phone",
     "token": "synthetic-token-not-a-credential", "default": true,
     "endpoints": ["https://example.invalid/device-relay/"]}
  ]
}
```

With no `JOONS_LINK_ENDPOINT` override, `endpoint_for` selects the device's
first endpoint and trims its trailing slash. A synthetic `link.devices`
result excerpt would include
`{"ok":true,"devices":[{"device_id":"fixture-device","name":"fixture-phone","default":true,"has_token":true,"endpoints":["https://example.invalid/device-relay/"]}]}`;
the actual result also has `config_path`, `transport` and `route`. The
fixture token is never included in this result. Do not treat these examples
as measured output.

MCP `link.status` with `{}` in isolated probe mode returns the complete
structured value `{"ok":true,"probe":true,"tool":"link.status","note":"isolated contract probe; no relay or phone contacted"}`.
With probe mode off and missing config, `status` instead returns an excerpt
`{"ok":false,"online":null,"code":"NOT_CONFIGURED"}` with error and build
metadata. For a reachable relay responding HTTP 503, `diagnose` can return
`"ok":false` with `relay_health` containing
`{"reachable":true,"http_status":503,"body":null}`; reachability is not
HTTP success. The body can be null for a JSON null or a decoding failure. These paths are defined by `status` and `diagnose` in
[`src/tools.rs`](src/tools.rs).

### Worked diagnosis → repair → verification

These procedures describe future work only; all network, phone, credential,
and deployment actions require their own authorization.

1. **`NOT_CONFIGURED` despite an existing file.** Diagnosis: inspect the
   redacted config path in the error and the selection order; a nonempty
   `JOONS_LINK_CONFIG` suppresses all fallback candidates, and an invalid
   first file is not skipped. Repair: the authorized operator corrects the
   setting or the selected file, preserving credentials privately.
   Verification: compare local `devices` output against an agreed synthetic
   fixture or redacted expected metadata, including `has_token`; this does
   not test the relay or phone.
2. **Relay reachable but phone offline.** Diagnosis: `diagnose` reports
   reachability while `status` reports `DEVICE_OFFLINE_OR_UNRESPONSIVE`, or
   `OFFLINE` on an expired job; distinguish the relay HTTP
   status, selected endpoint and route label from the phone polling/job path.
   A timeout does not prove the job did not execute. Repair: an authorized
   operator investigates the phone app's connection and matching relay
   configuration; do not blindly replay a potentially mutating job.
   Verification: first inspect job state using the available operator
   procedure; only with consent submit a fresh read-only status request and
   inspect both `online` and the phone reply. A reply can carry `ok:false`. If `online` is `false` or `null`, read `code` and `error` before drawing conclusions about device availability. A healthy `/healthz` alone is
   insufficient.
3. **Rejected token.** Diagnosis: HTTP 401/403 maps to `unauthorized` before
   decoding the response body. Other non-2xx action responses yield `relay_error`. Repair: arrange authorized
   reissue of the matching connection file and phone config, never printing
   the token. Verification: verify token presence locally, then, if approved,
   perform a real status check; `has_token:true` only confirms nonempty text.

## Diagnosis, security and consent

Timeout defaults to 30 seconds (status: 8 seconds), clamped to 1–110 seconds;
each HTTP request has its own timeout, so elapsed wall time need not exactly
match the job wait. `not_configured` means missing/unreadable/malformed config,
device, token or endpoint; `offline` means relay expiry;
`relay_unreachable` means the relay was unreachable or its health check was
not 2xx, while `device_offline_or_unresponsive` means the relay was healthy
or answered a request before the phone failed to answer in time.
`unauthorized` means HTTP 401/403; a non-JSON response is reported as
`relay_error`. Other relay protocol failures are `relay_error`; invalid
device, action or params are invalid arguments. Check config selection and redacted output, then relay health,
then authorized phone availability; do not equate a healthy relay with a
healthy phone. Inspect phone-side `ok` and error details separately.

Token values are sent as bearer authorization, not command-line arguments;
protect the config file, health body and diagnostic output nevertheless.
Only `has_token` is printed by `devices`, but IDs, endpoints, route and
responses remain sensitive. Obtain specific consent for access and for each
state-changing action. Never paste credentials, personal phone content or real
identifiers into documentation or logs.

## Maintenance, upgrade and rollback

Respect [AGENTS](AGENTS.md): isolated work, stable schemas and fixtures,
version incompatible wire changes, focused failing tests before changes, and
the listed formatting, lint, locked tests, release build and contract checks.
Its `python3 tests/contracts.py` instruction references a path absent in this
checkout. Report it as unavailable and ask the maintainer for the intended
check; do not silently run another module's script or claim this one passed.
The README documents a `joons-developer check`; isolated probes cover neither
the live relay nor the phone. Authorized live MCP validation is a separate
step. Record actual revision, target OS and results; do not claim unrun tests.

Before upgrading, compare config, action mappings, schema, relay/app protocol
and TLS dependencies; securely retain the known-good binary and configuration
without exposing tokens. After approval, validate local and isolated contracts
before authorized live checks. On regression stop calls and restore the
previous verified binary/configuration using the approved deployment process;
verify local behavior first. Rollback cannot undo already executed jobs or
disclose whether an in-flight job completed: inspect its actual state before
any retry. Only maintainers publish releases.

## GitHub-only handoff

For an authorized future change, use the repository's GitHub source browser:

1. Locate the failing symbol in [`src/tools.rs`](src/tools.rs)
   (`load_config`, `endpoint_for`, `call_phone`, `status` or `diagnose`) or
   [`src/mcp.rs`](src/mcp.rs) (`schema_for` or `resolve_action`); compare
   [`link.contract.json`](link.contract.json) and the related unit tests.
2. Edit on a new branch or fork and open a pull request only with publication
   approval. Inspect the whole diff, route/approval and contract boundaries,
   and the checks GitHub actually reports; do not call missing checks passing
   or add workflows contrary to [AGENTS](AGENTS.md).
3. Attach an approved sanitized reproduction using the synthetic fixture,
   expected and actual results, revision and platform. Remove tokens, actual
   device identifiers, endpoints, paths and phone content; disclose that
   `tests/contracts.py` is absent.
4. Hand native Windows/Linux checks, authorized relay/phone MCP verification,
   release and deployment to a maintainer; browser-only review cannot establish
   those results. Separate observed checks from unverified behavior.
5. If reverting a merged change is necessary, obtain approval and submit a
   reviewed revert PR for that specific change; inspect its diff and available
   checks, then have the maintainer verify the restored client and authorized
   connection. A source revert cannot undo submitted jobs; determine job state
   before any retry.
