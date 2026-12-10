//! MCP server CRUD, connectivity testing, per-tool policy updates, and pre-call tool invocations.

use std::sync::{Arc, PoisonError};

use chrono::Utc;
use core_types::{McpInvocationOrigin, McpInvocationRecord};
use live_agent::{canonicalize_json, DEFAULT_MCP_ENTRY_MAX_CHARS};
use mcp_host::{redact_secret as redact_mcp_secret, McpServerConfig, McpTransportConfig};
use uuid::Uuid;

use crate::dto::{
    McpServerDto, McpServerStateDto, McpServerTestResultDto, McpTransportInput,
    RunPreCallMcpToolInput, SetMcpToolPolicyInput, UpsertMcpServerInput,
};
use crate::error::AppError;
use crate::events::{McpResultEvent, SessionRuntimeEvent};

use super::pipeline::flush_live_events;
use super::scoping::{relative_now_ms, scope_mcp_record, truncate_utf8_chars};
use super::SessionManager;

impl SessionManager {
    /// Lists configured MCP servers merged with live pool status, discovered tools, and `has_auth_token` flags.
    ///
    /// # Errors
    ///
    /// Currently infallible; returns [`AppError`] only on unexpected runtime errors.
    pub async fn list_mcp_servers(&self) -> Result<Vec<McpServerDto>, AppError> {
        let configs = self
            .mcp_config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .servers
            .clone();
        let mut out = Vec::with_capacity(configs.len());
        for cfg in &configs {
            out.push(self.build_mcp_server_dto(cfg).await);
        }
        Ok(out)
    }

    /// Creates or updates an MCP server in `mcp_servers.json` and stores any Bearer token exclusively in [`storage_export::SecretStore`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`], [`AppError::SecretStore`], or [`AppError::Mcp`] on validation or persistence failure.
    pub async fn upsert_mcp_server(
        &self,
        input: UpsertMcpServerInput,
    ) -> Result<Vec<McpServerDto>, AppError> {
        let server_id = input.id.trim().to_owned();
        if server_id.is_empty() {
            return Err(AppError::InvalidInput(
                "MCP server id must not be empty".to_owned(),
            ));
        }

        let prev_ref = {
            let cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cfg_file
                .server(&server_id)
                .and_then(|s| s.auth_secret_ref().map(ToOwned::to_owned))
        };

        let raw_token_ref = input.auth_token.as_deref();
        let transport = match input.transport {
            McpTransportInput::Stdio { command, args, env } => {
                McpTransportConfig::Stdio { command, args, env }
            }
            McpTransportInput::StreamableHttp {
                url,
                auth_secret_ref,
            } => {
                let trimmed_url = url.trim().to_owned();
                mcp_host::validate_server_url(&trimmed_url)?;

                let requested_ref = auth_secret_ref
                    .map(|r| r.trim().to_owned())
                    .filter(|r| !r.is_empty());

                let final_ref = match raw_token_ref {
                    Some(raw) if !raw.trim().is_empty() => {
                        let key = requested_ref
                            .or(prev_ref)
                            .unwrap_or_else(|| format!("mcp-server-{server_id}-bearer"));
                        self.secrets.set_secret(&key, raw.trim())?;
                        Some(key)
                    }
                    Some(_) => {
                        if let Some(key) = requested_ref.or(prev_ref) {
                            self.secrets.delete_secret(&key)?;
                        }
                        None
                    }
                    None => {
                        let candidate = requested_ref.or(prev_ref);
                        match candidate {
                            Some(key) if self.secrets.has_secret(&key).unwrap_or(false) => {
                                Some(key)
                            }
                            _ => None,
                        }
                    }
                };

                McpTransportConfig::StreamableHttp {
                    url: trimmed_url,
                    auth_secret_ref: final_ref,
                }
            }
        };

        let new_cfg = McpServerConfig {
            id: server_id.clone(),
            name: input.name.trim().to_owned(),
            enabled: input.enabled,
            default_tool_policy: input.default_tool_policy.map(Into::into),
            tool_policies: input
                .tool_policies
                .into_iter()
                .map(|(k, v)| (k, v.into()))
                .collect(),
            transport,
        };
        new_cfg.validate().map_err(|err| {
            AppError::InvalidInput(redact_mcp_secret(&err.to_string(), raw_token_ref))
        })?;

        let updated_file = {
            let mut cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(existing) = cfg_file.servers.iter_mut().find(|s| s.id == server_id) {
                *existing = new_cfg.clone();
            } else {
                cfg_file.servers.push(new_cfg.clone());
            }
            cfg_file.validate().map_err(|err| {
                AppError::InvalidInput(redact_mcp_secret(&err.to_string(), raw_token_ref))
            })?;
            cfg_file
        };

        self.persist_mcp_config(&updated_file).await?;
        {
            let mut guard = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = updated_file;
        }

        if !new_cfg.enabled {
            let _ = self.mcp_pool.disconnect_server(&server_id).await;
        } else if self.mcp_pool.server_status(&server_id).await.is_some() {
            let bearer = self.resolve_mcp_bearer(&new_cfg)?;
            let _ = self.mcp_pool.connect_server(new_cfg, bearer).await;
        }

        self.list_mcp_servers().await
    }

    /// Deletes a configured MCP server, disconnects it from the pool, and clears any unused Bearer token.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Mcp`] or [`AppError::SecretStore`] on persistence or cleanup failure.
    pub async fn delete_mcp_server(&self, server_id: &str) -> Result<Vec<McpServerDto>, AppError> {
        let (updated_file, removed_ref, still_referenced) = {
            let mut cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let removed_ref = cfg_file
                .server(server_id)
                .and_then(|s| s.auth_secret_ref().map(ToOwned::to_owned));
            cfg_file.servers.retain(|s| s.id != server_id);
            let still_referenced = removed_ref.as_deref().is_some_and(|key| {
                cfg_file
                    .servers
                    .iter()
                    .any(|s| s.auth_secret_ref() == Some(key))
            });
            (cfg_file, removed_ref, still_referenced)
        };

        self.persist_mcp_config(&updated_file).await?;
        {
            let mut guard = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = updated_file;
        }
        let _ = self.mcp_pool.disconnect_server(server_id).await;
        if let Some(ref_key) = removed_ref {
            if !still_referenced {
                let _ = self.secrets.delete_secret(&ref_key);
            }
        }
        self.list_mcp_servers().await
    }

    /// Tests connectivity to a configured MCP server, discovers tools, and returns a redacted test summary.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] if `server_id` is unknown, or [`AppError::SecretStore`] if keyring access fails.
    pub async fn test_mcp_server(
        &self,
        server_id: &str,
    ) -> Result<McpServerTestResultDto, AppError> {
        let cfg = {
            let cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cfg_file.server(server_id).cloned().ok_or_else(|| {
                AppError::InvalidInput(format!("unknown MCP server `{server_id}`"))
            })?
        };
        let bearer = self.resolve_mcp_bearer(&cfg)?;
        let bearer_for_redact = bearer.clone();

        match self.mcp_pool.connect_server(cfg, bearer).await {
            Ok(tools) => {
                let tool_count = u32::try_from(tools.len()).unwrap_or(u32::MAX);
                Ok(McpServerTestResultDto {
                    server_id: server_id.to_owned(),
                    ok: true,
                    state: McpServerStateDto::Connected,
                    tool_count,
                    tools: tools.into_iter().map(Into::into).collect(),
                    error: None,
                })
            }
            Err(err) => {
                let redacted = redact_mcp_secret(&err.to_string(), bearer_for_redact.as_deref());
                let state = self
                    .mcp_pool
                    .server_status(server_id)
                    .await
                    .map(|s| s.state.into())
                    .unwrap_or(McpServerStateDto::Failed);
                Ok(McpServerTestResultDto {
                    server_id: server_id.to_owned(),
                    ok: false,
                    state,
                    tool_count: 0,
                    tools: Vec::new(),
                    error: Some(redacted),
                })
            }
        }
    }

    /// Updates a single MCP tool's execution policy in `mcp_servers.json` and live inside [`mcp_host::McpServerPool`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] if the server or tool name is invalid, or [`AppError::Mcp`] on save error.
    pub async fn set_mcp_tool_policy(
        &self,
        input: SetMcpToolPolicyInput,
    ) -> Result<McpServerDto, AppError> {
        let tool_name = input.tool_name.trim().to_owned();
        if tool_name.is_empty() {
            return Err(AppError::InvalidInput(
                "MCP tool name must not be empty".to_owned(),
            ));
        }

        let (updated_file, updated_server) = {
            let mut cfg_file = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let server = cfg_file
                .servers
                .iter_mut()
                .find(|s| s.id == input.server_id)
                .ok_or_else(|| {
                    AppError::InvalidInput(format!("unknown MCP server `{}`", input.server_id))
                })?;
            server.tool_policies.insert(tool_name, input.policy.into());
            let server_clone = server.clone();
            (cfg_file, server_clone)
        };

        self.persist_mcp_config(&updated_file).await?;
        {
            let mut guard = self
                .mcp_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = updated_file;
        }

        if self
            .mcp_pool
            .server_status(&updated_server.id)
            .await
            .is_some()
        {
            let _ = self
                .mcp_pool
                .set_tool_policies(
                    &updated_server.id,
                    updated_server.default_tool_policy,
                    updated_server.tool_policies.clone(),
                )
                .await;
        }

        Ok(self.build_mcp_server_dto(&updated_server).await)
    }

    /// Executes an MCP tool manually during pre-call preparation (or live) and emits [`McpResultEvent`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`] for invalid JSON arguments or unknown server, or
    /// [`AppError::Mcp`] / [`AppError::Agent`] if connecting or invoking the tool fails.
    pub async fn run_pre_call_mcp_tool(
        &self,
        input: RunPreCallMcpToolInput,
    ) -> Result<McpInvocationRecord, AppError> {
        let trimmed_args = input.arguments_json.trim();
        let arguments: serde_json::Value = if trimmed_args.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(trimmed_args).map_err(|err| {
                AppError::InvalidInput(format!("arguments_json must be valid JSON: {err}"))
            })?
        };
        if !arguments.is_object() {
            return Err(AppError::InvalidInput(
                "arguments_json must be a JSON object".to_owned(),
            ));
        }

        self.ensure_mcp_server_connected(&input.server_id).await?;

        let active_ctx = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.active.as_ref().map(|active| {
                (
                    active.meeting_id.clone(),
                    active.started_at_ms,
                    Arc::clone(&active.orchestrator),
                    active.live_event_flush_tx.clone(),
                )
            })
        };

        if let Some((meeting_id, started_at_ms, orchestrator, flush_tx)) = active_ctx {
            let now_ms = relative_now_ms(started_at_ms);
            let record = orchestrator
                .run_pre_call_mcp_tool(&input.server_id, &input.tool_name, arguments, now_ms)
                .await?;
            flush_live_events(&flush_tx).await;
            return Ok(scope_mcp_record(&meeting_id, record));
        }

        let canonical_args = canonicalize_json(&arguments);
        let call_res = self
            .mcp_pool
            .call_tool(&input.server_id, &input.tool_name, arguments)
            .await?;
        let now_ms = u64::try_from(Utc::now().timestamp_millis().max(0)).unwrap_or(0);
        let summary = truncate_utf8_chars(&call_res.summary_text, DEFAULT_MCP_ENTRY_MAX_CHARS);
        let record = McpInvocationRecord {
            id: format!("precall-{}", Uuid::new_v4()),
            origin: McpInvocationOrigin::PreCall,
            parent_ask_id: None,
            server_id: input.server_id,
            tool_name: input.tool_name,
            arguments_json: canonical_args,
            status: call_res.final_invocation_status(),
            result_summary: Some(summary),
            raw_result_json: Some(call_res.raw_json),
            duration_ms: call_res.duration_ms,
            created_at_ms: now_ms,
        };

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.staged_pre_call_invocations.len() >= 32 {
                guard.staged_pre_call_invocations.remove(0);
            }
            guard.staged_pre_call_invocations.push(record.clone());
        }

        self.event_sink
            .emit(SessionRuntimeEvent::McpResult(McpResultEvent {
                record: record.clone(),
            }));

        Ok(record)
    }
}
