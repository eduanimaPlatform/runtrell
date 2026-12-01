# ACP agent and MCP tools

The `runtrell` crate exposes an [ACP v1 agent](https://agentclientprotocol.com/protocol/v1/overview)
for editor integration and an [MCP 2026-07-28 client](https://modelcontextprotocol.io/specification/2026-07-28)
for tools. Both use the runtime's operation ledger, authorization, budgets and
approval routes. The same runtime can drive a turn from an embedded application.

## Serve an ACP agent

Implement `runtrell::acp::SessionHost` in the executable launched by your ACP
client. Start a Tokio runtime, send diagnostics to stderr, and await
`runtrell::acp::serve_stdio(Arc::new(host))`. Tests and embedders can pass an SDK
transport to `acp::serve`.

1. In `SessionHost::open`, resolve the requested absolute `cwd` to a workspace
   authorized for the connection's principal. Return session state containing
   the workspace, model configuration and conversation context. Accept
   client-supplied stdio MCP entries only after checking them against a
   host-owned allowlist. Resolve entries to approved launch configurations and
   bind the approved tools before returning the session. Reject entries you
   cannot service.
2. In `SessionHost::prepare`, admit a new Run for the text prompt and obtain a
   claim. Bind the Run to the session and its current context where the host
   retains conversation history. Configure the workspace and execution tools
   with the isolated backend required by the deployment. Use a bounded Run
   deadline and a claim that is valid for the turn, with renewal if necessary.
3. Construct the Runtime using `context.policy(host_policy)` and return
   `(Arc::new(runtime), claim)`. This tuple implements `acp::Turn` using
   `Runtime::drive`, `Runtime::cancel` and committed observations. A host can
   wrap it to manage its session history or worker lease.

The client initializes ACP v1 and sends `session/new` to obtain a
connection-scoped ID. `session/prompt` accepts text and waits for the turn to
finish. One prompt may run at a time on the connection. Multiple sessions can
be open. Session IDs expire on disconnect. The host owns conversation context
within a session. History reload, IDE file and terminal operations, non-text
prompts, and runtime model switching are outside this surface.

During a turn, `session/update` reports pending, dispatched and settled tool
items by operation ID. On observation lag the adapter projects committed
operations and suppresses duplicate status updates. The finalized Run output
arrives as an agent message before the prompt response. The adapter does not
send raw tool arguments, raw tool output, or provider token deltas as ACP
updates.

### Review and stop

In `Policy::approval_routes`, put `acp::CLIENT_REVIEWER` in the chain wherever
the connected ACP user should review an operation. Other named routes are
handled by the host's `Policy::review`. A route specifies a finite timeout and
whether expiry advances to the next reviewer.

| ACP option ID | ACP option kind | Runtime decision |
| --- | --- | --- |
| `allow-once` | `allow_once` | Permit this single send |
| `deny` | `reject_once` | Reject this send |
| `escalate` | `reject_once` | Forward to the next configured reviewer |

The escalation option, labeled `引き継ぐ`, appears when the chain has a next reviewer. Escalation
records the routing decision and keeps the operation unsent while the next
reviewer decides. Ordinary permission, claim, deadline and budget checks still
apply. A disconnected or cancelled reviewer cannot authorize a send. Tool
rejection appears in the tool status. If the Run fails as a result, the prompt
returns an RPC error.

Send `session/cancel` for the session that owns the active prompt. The
notification has no reply. The eventual prompt response reports
`stopReason: "cancelled"`. Two optional fields in `_meta` distinguish store
acceptance (`runtrell/cancellationAccepted`) from confirmed physical stop
(`runtrell/stopConfirmed`). When work may still be running, prompt admission
stays closed for that connection. The runtime host retains the Run for
reconciliation.
On a clean connection close the adapter cancels the active turn and drains the
driver. Recovery after process loss uses the runtime's durable store.

## Connect MCP tools over stdio

Use a trusted, host-configured executable or isolation launcher. Clear its
inherited environment and provide only the required values. The command runs
with the permissions of the supplied launcher. For example, inside host setup:

```rust,ignore
use std::{sync::Arc, time::Duration};
use runtrell::{assembly::RegisteredTool, mcp::McpClient};
use tokio::process::Command;

let mut command = Command::new(approved_launcher);
command.args(approved_arguments).env_clear().current_dir(approved_cwd);
let client = Arc::new(McpClient::connect_stdio(command, Duration::from_secs(5)).await?);
let tool = client.bind_tool("read_status", host_descriptor)?;
runtime_tools.push(RegisteredTool::new(tool));
```

`connect_stdio` uses `server/discover` and requires revision 2026-07-28 with
tool support. It follows `tools/list` cursors and pins the catalog to that
connection. If the peer advertises list changes, the client subscribes before
listing and invalidates the binding when the tool list changes or the
subscription ends. Reconnect and register the new bindings for new Runs.
A tool receives the input schema and a binding-specific version from discovery.
The host provides the local alias, account, permission and resource limits.
Register unmetered tools whose usage inside the runtime is zero. Server
annotations do not grant permissions or imply retry safety.

A tool requires a configured approval route for every physical send. Register
it in `Runtime::tools` and let the driver invoke it, so that accounting and
approval run before `tools/call`. It sends once and returns the MCP result
envelope as tool output, including `isError` for a server-reported tool error.
A lost or unusable response is an unresolved outcome. An MCP cancellation
notification carries no physical-stop receipt. The adapter does not retry the
call or turn reconnection into a receipt.

This client supports stdio tool discovery and calls. Legacy MCP initialization,
HTTP, MCP server mode, and interactive input requested by the MCP server are
outside the current surface.

## SDKs

The adapters use the official Rust SDKs
[`agent-client-protocol` 5.6.1](https://docs.rs/agent-client-protocol/5.6.1)
and [`rmcp` 3.12.0](https://docs.rs/rmcp/3.12.0), both Apache-2.0.
