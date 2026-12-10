//! Internal MCP pool connection, secret resolution, config persistence, and DTO mapping helpers.

use std::sync::PoisonError;

use mcp_host::{McpConfigFile, McpServerConfig};

use crate::dto::McpServerDto;
use crate::error::AppError;

use super::SessionManager;

impl SessionManager {
    pub(super) async fn connect_enabled_mcp_servers(&self) {
        let enabled_servers: Vec<McpServerConfig> = {
            let cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cfg_file
                .servers
                .iter()
                .filter(|s| s.enabled)
                .cloned()
                .collect()
        };

        for cfg in enabled_servers {
            let already_connected = self
                .mcp_pool
                .server_status(&cfg.id)
                .await
                .is_some_and(|st| st.state == mcp_host::McpServerState::Connected);
            if already_connected {
                continue;
            }
            let bearer = match self.resolve_mcp_bearer(&cfg) {
                Ok(token) => token,
                Err(err) => {
                    eprintln!("MCP secret lookup failed for {}: {err}", cfg.id);
                    continue;
                }
            };
            if let Err(err) = self.mcp_pool.connect_server(cfg, bearer).await {
                eprintln!("MCP server connect failed during startup: {err}");
            }
        }
    }

    pub(super) async fn ensure_mcp_server_connected(
        &self,
        server_id: &str,
    ) -> Result<(), AppError> {
        let cfg = {
            let cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cfg_file.server(server_id).cloned().ok_or_else(|| {
                AppError::InvalidInput(format!("unknown MCP server `{server_id}`"))
            })?
        };
        if !cfg.enabled {
            return Err(AppError::InvalidInput(format!(
                "MCP server `{server_id}` is disabled"
            )));
        }
        let connected = self
            .mcp_pool
            .server_status(server_id)
            .await
            .is_some_and(|s| s.state == mcp_host::McpServerState::Connected);
        if !connected {
            let bearer = self.resolve_mcp_bearer(&cfg)?;
            self.mcp_pool.connect_server(cfg, bearer).await?;
        }
        Ok(())
    }

    pub(super) fn resolve_mcp_bearer(
        &self,
        cfg: &McpServerConfig,
    ) -> Result<Option<String>, AppError> {
        match cfg.auth_secret_ref() {
            Some(ref_key) => Ok(self.secrets.get_secret(ref_key)?),
            None => Ok(None),
        }
    }

    pub(super) async fn persist_mcp_config(
        &self,
        cfg_file: &McpConfigFile,
    ) -> Result<(), AppError> {
        let path = self.paths.mcp_servers_path();
        let cloned = cfg_file.clone();
        tokio::task::spawn_blocking(move || cloned.save(&path))
            .await
            .map_err(|err| AppError::Internal(format!("save mcp config task failed: {err}")))??;
        Ok(())
    }

    pub(super) async fn build_mcp_server_dto(&self, cfg: &McpServerConfig) -> McpServerDto {
        let has_auth_token = cfg
            .auth_secret_ref()
            .map(|r| self.secrets.has_secret(r).unwrap_or(false))
            .unwrap_or(false);
        let status = self.mcp_pool.server_status(&cfg.id).await;
        let tools = self
            .mcp_pool
            .list_tools(Some(&cfg.id))
            .await
            .unwrap_or_default();
        McpServerDto::from_config_and_runtime(cfg, has_auth_token, status.as_ref(), tools)
    }
}
