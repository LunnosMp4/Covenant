//! `ipc/mcp.ts` — MCP servers.
//!
//! The stored server list is real: it lives in `config.mcpServers` and is read
//! and written here. Connecting, syncing tools and calling tools need the
//! JSON-RPC client (`covenant-mcp`, still a placeholder), so those three answer
//! `NOT_IMPLEMENTED`.

use std::sync::Arc;

use covenant_core::mcp::McpServer;
use covenant_core::protocol::{McpCommand, McpEvent, UiError};
use serde_json::json;
use uuid::Uuid;

use crate::commands::Dispatcher;

impl Dispatcher {
    pub(crate) async fn mcp(&self, command: McpCommand) {
        match command {
            McpCommand::List => self.list_servers().await,
            McpCommand::Save(server) => self.save_server(*server).await,
            McpCommand::Delete(id) => self.delete_server(id).await,
            McpCommand::Connect(_) | McpCommand::Disconnect(_) | McpCommand::Sync(_) => {
                self.not_implemented(
                    "mcp.connect",
                    "MCP sessions need covenant-mcp's JSON-RPC client (not ported yet).",
                );
            }
            McpCommand::CallTool { tool, .. } => self.not_implemented(
                "mcp.call-tool",
                format!("MCP tool `{tool}` needs covenant-mcp's JSON-RPC client (not ported yet)."),
            ),
        }
    }

    async fn list_servers(&self) {
        let store = Arc::clone(&self.services.config);
        match self
            .blocking("read mcp servers", move || store.read())
            .await
        {
            Ok(config) => self.ui.mcp(McpEvent::Servers(config.mcp_servers)),
            Err(error) => self.ui.error(error),
        }
    }

    async fn save_server(&self, mut server: McpServer) {
        let name = server.name.trim().to_string();
        if name.is_empty() {
            self.ui.error(UiError::new(
                "INVALID_MCP_SERVER",
                "An MCP server needs a name.",
            ));
            return;
        }
        server.name = name;
        if server.id.trim().is_empty() {
            server.id = Uuid::new_v4().to_string();
        }
        let store = Arc::clone(&self.services.config);
        match self
            .blocking("save mcp server", move || {
                let config = store.read()?;
                let mut servers = config.mcp_servers;
                servers.retain(|existing| existing.id != server.id);
                servers.push(server.clone());
                store.update(json!({ "mcpServers": servers }))
            })
            .await
        {
            Ok(config) => self.ui.mcp(McpEvent::Servers(config.mcp_servers)),
            Err(error) => self.ui.error(error),
        }
    }

    async fn delete_server(&self, id: String) {
        let store = Arc::clone(&self.services.config);
        match self
            .blocking("delete mcp server", move || {
                let config = store.read()?;
                let mut servers = config.mcp_servers;
                servers.retain(|server| server.id != id);
                store.update(json!({ "mcpServers": servers }))
            })
            .await
        {
            Ok(config) => self.ui.mcp(McpEvent::Servers(config.mcp_servers)),
            Err(error) => self.ui.error(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::{temp_root, Harness};
    use covenant_core::protocol::{AppCommand, AppEvent};

    fn harness(name: &str) -> Harness {
        Harness::new(temp_root(name), crate::chat_backend::default_backend())
    }

    fn servers(events: &[AppEvent]) -> Option<Vec<McpServer>> {
        events.iter().find_map(|event| match event {
            AppEvent::Mcp(McpEvent::Servers(servers)) => Some(servers.clone()),
            _ => None,
        })
    }

    #[tokio::test]
    async fn servers_round_trip_through_config() {
        let mut harness = harness("mcp-save");
        let server = McpServer::new("", "Excalidraw", "http://localhost:3000");
        harness
            .run(AppCommand::Mcp(McpCommand::Save(Box::new(server))))
            .await;
        let saved = servers(&harness.events()).expect("servers");
        assert_eq!(saved.len(), 1);
        assert!(!saved[0].id.is_empty(), "a missing id is generated");

        harness.run(AppCommand::Mcp(McpCommand::List)).await;
        let listed = servers(&harness.events()).expect("servers");
        assert_eq!(listed.len(), 1);

        let id = listed[0].id.clone();
        harness.run(AppCommand::Mcp(McpCommand::Delete(id))).await;
        let remaining = servers(&harness.events()).expect("servers");
        assert!(remaining.is_empty());
    }

    #[tokio::test]
    async fn nameless_servers_are_rejected() {
        let mut harness = harness("mcp-invalid");
        harness
            .run(AppCommand::Mcp(McpCommand::Save(Box::new(McpServer::new(
                "id",
                "  ",
                "http://localhost",
            )))))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "INVALID_MCP_SERVER"
        )));
    }

    #[tokio::test]
    async fn sync_is_not_implemented() {
        let mut harness = harness("mcp-sync");
        harness
            .run(AppCommand::Mcp(McpCommand::Sync("id".into())))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "NOT_IMPLEMENTED"
        )));
    }
}
