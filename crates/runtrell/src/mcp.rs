// SPDX-License-Identifier: Apache-2.0
//! MCP 2026-07-28 tool client over a host-configured stdio connection.
use crate::{
    AmbiguityEvidence, AmbiguityReason, Error, ExternalResult, Lookup, Result, RunRecord, Tool,
    ToolContext, ToolDescriptor, Usage,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, PaginatedRequestParams, ProtocolVersion,
    SubscriptionFilterBuilder,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, NotificationContext, RunningService};
use rmcp::{ClientHandler, RoleClient, transport::TokioChildProcess};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::process::Command;

/// Read-only discovery data. Registration and grants are supplied by the host.
pub use rmcp::model::Tool as DiscoveredTool;

#[derive(Default)]
struct Handler {
    changed: Arc<AtomicBool>,
}

impl ClientHandler for Handler {
    async fn on_tool_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.changed.store(true, Ordering::Release);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("MCP server could not be started")]
    Spawn,
    #[error("MCP discovery failed")]
    Discovery,
    #[error("MCP server did not negotiate 2026-07-28 with tool support")]
    Incompatible,
    #[error("MCP tool catalog could not be pinned")]
    Catalog,
    #[error("MCP discovery or listing timed out")]
    Timeout,
}

/// A connection and its immutable discovery snapshot. Each connection gets a
/// distinct binding, including when the same executable is started again.
pub struct McpClient {
    service: RunningService<RoleClient, Handler>,
    catalog: BTreeMap<String, DiscoveredTool>,
    binding: uuid::Uuid,
    timeout: Duration,
}

impl McpClient {
    /// Spawn an approved server command. Its environment, filesystem access and
    /// process isolation are the caller's responsibility.
    pub async fn connect_stdio(
        command: Command,
        timeout: Duration,
    ) -> std::result::Result<Self, ConnectError> {
        let transport = TokioChildProcess::new(command).map_err(|_| ConnectError::Spawn)?;
        let service = tokio::time::timeout(
            timeout,
            Handler::default().serve_with_lifecycle(
                transport,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            ),
        )
        .await
        .map_err(|_| ConnectError::Timeout)?
        .map_err(|_| ConnectError::Discovery)?;
        let peer = service
            .peer_info()
            .filter(|peer| peer.protocol_version == ProtocolVersion::V_2026_07_28)
            .ok_or(ConnectError::Incompatible)?;
        let tools = peer
            .capabilities
            .tools
            .as_ref()
            .ok_or(ConnectError::Incompatible)?;
        if tools.list_changed == Some(true) {
            let mut changes = tokio::time::timeout(
                timeout,
                service.listen(
                    SubscriptionFilterBuilder::default()
                        .tools_list_changed()
                        .build(),
                ),
            )
            .await
            .map_err(|_| ConnectError::Timeout)?
            .map_err(|_| ConnectError::Catalog)?;
            if changes.acknowledged().tools_list_changed != Some(true) {
                return Err(ConnectError::Catalog);
            }
            let changed = service.service().changed.clone();
            tokio::spawn(async move {
                // A change or loss of the subscription invalidates the snapshot.
                let _ = changes.next().await;
                changed.store(true, Ordering::Release);
            });
        }
        let catalog = tokio::time::timeout(timeout, async {
            let mut catalog = BTreeMap::new();
            let mut seen = BTreeSet::new();
            let mut cursor = None;
            loop {
                let page = service
                    .list_tools(Some(PaginatedRequestParams::default().with_cursor(cursor)))
                    .await
                    .map_err(|_| ConnectError::Catalog)?;
                for tool in page.tools {
                    if catalog.insert(tool.name.to_string(), tool).is_some() {
                        return Err(ConnectError::Catalog);
                    }
                }
                let Some(next) = page.next_cursor else {
                    return Ok(catalog);
                };
                if !seen.insert(next.clone()) {
                    return Err(ConnectError::Catalog);
                }
                cursor = Some(next);
            }
        })
        .await
        .map_err(|_| ConnectError::Timeout)??;
        let client = Self {
            service,
            catalog,
            binding: uuid::Uuid::new_v4(),
            timeout,
        };
        client.check_binding().map_err(|_| ConnectError::Catalog)?;
        Ok(client)
    }

    pub fn tools(&self) -> &BTreeMap<String, DiscoveredTool> {
        &self.catalog
    }

    /// Register one approved, unmetered tool under a host-defined local alias.
    /// The host supplies its account, permission, limits and capability. The
    /// connection supplies the input schema and pins the catalog identity.
    pub fn bind_tool(
        self: &Arc<Self>,
        remote_name: &str,
        mut descriptor: ToolDescriptor,
    ) -> Result<McpTool> {
        self.check_binding()?;
        let tool = self.catalog.get(remote_name).ok_or(Error::NotFound)?;
        descriptor.version = format!("{}:{}", descriptor.version, self.binding);
        descriptor.input_schema = Value::Object((*tool.input_schema).clone());
        descriptor.output_schema = json!({"type":"object"});
        descriptor.side_effect = true;
        descriptor.retry.max_attempts = 1;
        Ok(McpTool {
            connection: self.clone(),
            name: remote_name.into(),
            descriptor,
        })
    }

    fn check_binding(&self) -> Result<()> {
        if self.service.is_closed() || self.service.service().changed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        Ok(())
    }
}

/// Register through the normal runtime tool registry. Each send needs an
/// approval chain and tool authorization, independently of server annotations.
pub struct McpTool {
    connection: Arc<McpClient>,
    name: String,
    descriptor: ToolDescriptor,
}

impl Tool for McpTool {
    fn descriptor(&self) -> ToolDescriptor {
        self.descriptor.clone()
    }

    fn requires_approval(&self) -> bool {
        true
    }

    async fn authorize_input(&self, _: &RunRecord, _: &Value) -> Result<()> {
        self.connection
            .check_binding()
            .map_err(|_| Error::PermissionDenied)
    }

    async fn invoke(&self, _: &ToolContext, input: Value) -> Result<ExternalResult> {
        if self.connection.check_binding().is_err() {
            return Err(Error::PermissionDenied);
        }
        let Value::Object(arguments) = input else {
            return Err(Error::InvalidToolInput {
                path: String::new(),
                hint: "Pass a JSON object".into(),
            });
        };
        let response = tokio::time::timeout(
            self.connection.timeout,
            self.connection.service.call_tool_once(
                CallToolRequestParams::new(self.name.clone()).with_arguments(arguments),
            ),
        )
        .await;
        let result = match response {
            Ok(Ok(CallToolResponse::Complete(result))) => result,
            Ok(Ok(CallToolResponse::InputRequired(_))) => {
                return Ok(ExternalResult::ambiguous(
                    AmbiguityEvidence::ReceiptObserved,
                    AmbiguityReason::InteractiveInputRequired,
                ));
            }
            _ => {
                return Ok(ExternalResult::ambiguous(
                    AmbiguityEvidence::InvocationStarted,
                    AmbiguityReason::ResponseLost,
                ));
            }
        };
        let output_schema = self.connection.catalog[&self.name].output_schema.as_ref();
        if let Some(schema) = output_schema
            && result.is_error != Some(true)
            && !result.structured_content.as_ref().is_some_and(|output| {
                crate::validate_schema(output, &Value::Object((**schema).clone())).is_ok()
            })
        {
            return Ok(ExternalResult::ambiguous(
                AmbiguityEvidence::ReceiptObserved,
                AmbiguityReason::ResponseDecode,
            ));
        }
        // Response metadata is protocol bookkeeping and is not model input.
        let mut result = result;
        result.meta = None;
        let output = serde_json::to_value(result).map_err(|_| Error::Storage)?;
        if serde_json::to_vec(&output)
            .map_err(|_| Error::Storage)?
            .len()
            > self.descriptor.max_output_bytes
        {
            return Ok(ExternalResult::ambiguous(
                AmbiguityEvidence::ReceiptObserved,
                AmbiguityReason::ResponseByteLimit,
            ));
        }
        Ok(ExternalResult::Applied {
            physical_evidence: None,
            output,
            usage: Usage::measured(0, 0, 0),
            external_id: None,
        })
    }

    async fn lookup(&self, _: &ToolContext, _: Value) -> Result<Lookup> {
        Ok(Lookup::Unknown)
    }
}
