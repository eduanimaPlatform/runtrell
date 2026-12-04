// SPDX-License-Identifier: Apache-2.0
//! Local interoperability peer. The official SDK handles lifecycle and wire I/O.
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    transport::stdio,
};
use serde_json::json;
use std::borrow::Cow;

struct StatusServer;

impl ServerHandler for StatusServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = json!({"type": "object", "additionalProperties": false});
        Ok(ListToolsResult::with_all_items(vec![Tool::new(
            "remote.status",
            "Read the service status",
            schema.as_object().unwrap().clone(),
        )]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != "remote.status" || !request.arguments.is_some_and(|args| args.is_empty())
        {
            return Err(ErrorData::invalid_params(
                "Expected remote.status with empty arguments",
                None,
            ));
        }
        Ok(CallToolResult::success(vec![ContentBlock::text("available")]).into())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    StatusServer.serve(stdio()).await?.waiting().await?;
    Ok(())
}
