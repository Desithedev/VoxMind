//! MCP server configuration model and the `mcp_servers.json` file format.
//!
//! The file only ever stores an `auth_secret_ref` (a key into the OS secret
//! store) for remote servers; raw Bearer tokens are never part of the schema,
//! and unknown fields (for example a smuggled `bearer_token`) are rejected.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::McpError;
use crate::policy::resolve_tool_policy;

/// Default file name of the MCP server configuration.
pub const MCP_CONFIG_FILE_NAME: &str = "mcp_servers.json";

/// Current schema version written by [`McpConfigFile::save`].
pub const MCP_CONFIG_VERSION: u32 = 1;

/// Execution policy for a single MCP tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPolicy {
    /// Runs automatically without asking the user (read-only tools only).
    AutoReadOnly,
    /// Requires a one-tap user approval before every run (safe default).
    #[default]
    RequireApproval,
    /// Hidden from the LLM tool catalog and never executed.
    Disabled,
}

/// How the host connects to an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpTransportConfig {
    /// Local server spawned as a child process speaking JSON-RPC over stdio.
    ///
    /// The program is executed directly (never through a shell).
    Stdio {
        /// Program to execute (absolute path or a name resolvable via `PATH`).
        command: String,
        /// Arguments passed verbatim to the program.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Extra environment variables for the child process.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    /// Remote server reached over MCP Streamable HTTP.
    StreamableHttp {
        /// `http` or `https` endpoint without userinfo credentials.
        url: String,
        /// Key of the Bearer token in the OS secret store, if the server needs auth.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_secret_ref: Option<String>,
    },
}

/// Configuration of one MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    /// Stable unique identifier.
    pub id: String,
    /// Human readable display name.
    pub name: String,
    /// Whether the server should be connected at all.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// User-chosen default policy for every tool of this server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_tool_policy: Option<ToolPolicy>,
    /// User-chosen per-tool policy overrides keyed by tool name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_policies: BTreeMap<String, ToolPolicy>,
    /// Transport settings.
    pub transport: McpTransportConfig,
}

fn default_enabled() -> bool {
    true
}

fn default_version() -> u32 {
    MCP_CONFIG_VERSION
}

impl McpServerConfig {
    /// Resolves the effective policy of `tool_name` given the server-provided
    /// `read_only_hint`, applying this server's user overrides.
    #[must_use]
    pub fn effective_tool_policy(
        &self,
        tool_name: &str,
        read_only_hint: Option<bool>,
    ) -> ToolPolicy {
        resolve_tool_policy(
            read_only_hint,
            self.default_tool_policy,
            self.tool_policies.get(tool_name).copied(),
        )
    }

    /// Returns the secret store key of the Bearer token, if any.
    #[must_use]
    pub fn auth_secret_ref(&self) -> Option<&str> {
        match &self.transport {
            McpTransportConfig::StreamableHttp {
                auth_secret_ref, ..
            } => auth_secret_ref.as_deref(),
            McpTransportConfig::Stdio { .. } => None,
        }
    }

    /// Validates identifiers, the stdio command, and the remote URL.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::InvalidConfig`] for an empty id, name, command, or
    /// secret reference, and [`McpError::InvalidUrl`] for a URL that is not
    /// `http`/`https` or that embeds userinfo credentials.
    pub fn validate(&self) -> Result<(), McpError> {
        if self.id.trim().is_empty() {
            return Err(McpError::InvalidConfig(
                "server id must not be empty".to_owned(),
            ));
        }
        if self.id.chars().any(char::is_control) {
            return Err(McpError::InvalidConfig(
                "server id must not contain control characters".to_owned(),
            ));
        }
        if self.name.trim().is_empty() {
            return Err(McpError::InvalidConfig(format!(
                "server {} must have a name",
                self.id
            )));
        }
        match &self.transport {
            McpTransportConfig::Stdio { command, args, env } => {
                if command.trim().is_empty() {
                    return Err(McpError::InvalidConfig(format!(
                        "server {} has an empty stdio command",
                        self.id
                    )));
                }
                let has_nul = command.contains('\0')
                    || args.iter().any(|a| a.contains('\0'))
                    || env
                        .iter()
                        .any(|(k, v)| k.contains('\0') || v.contains('\0'));
                if has_nul {
                    return Err(McpError::InvalidConfig(format!(
                        "server {} stdio settings must not contain NUL characters",
                        self.id
                    )));
                }
                if env.keys().any(|k| k.trim().is_empty() || k.contains('=')) {
                    return Err(McpError::InvalidConfig(format!(
                        "server {} has an invalid environment variable name",
                        self.id
                    )));
                }
            }
            McpTransportConfig::StreamableHttp {
                url,
                auth_secret_ref,
            } => {
                validate_server_url(url)?;
                if auth_secret_ref
                    .as_deref()
                    .is_some_and(|r| r.trim().is_empty())
                {
                    return Err(McpError::InvalidConfig(format!(
                        "server {} has an empty auth_secret_ref",
                        self.id
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Parses and validates a remote MCP endpoint URL.
///
/// Only `http` and `https` URLs with a host are accepted, and userinfo
/// (username or password) is rejected so credentials never live in config.
/// Error messages never echo the URL itself.
///
/// # Errors
///
/// Returns [`McpError::InvalidUrl`] when the URL is malformed, uses another
/// scheme, has no host, or embeds credentials.
pub fn validate_server_url(url: &str) -> Result<Url, McpError> {
    let parsed = Url::parse(url.trim())
        .map_err(|e| McpError::InvalidUrl(format!("url could not be parsed ({e})")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(McpError::InvalidUrl(format!(
            "scheme {} is not allowed, use http or https",
            parsed.scheme()
        )));
    }
    if parsed.password().is_some() || !parsed.username().is_empty() {
        return Err(McpError::InvalidUrl(
            "url must not contain userinfo credentials, store the token via auth_secret_ref"
                .to_owned(),
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(McpError::InvalidUrl("url must have a host".to_owned()));
    }
    Ok(parsed)
}

/// Contents of `mcp_servers.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfigFile {
    /// Schema version.
    #[serde(default = "default_version")]
    pub version: u32,
    /// Configured servers.
    #[serde(default)]
    pub servers: Vec<McpServerConfig>,
}

impl Default for McpConfigFile {
    fn default() -> Self {
        Self {
            version: MCP_CONFIG_VERSION,
            servers: Vec::new(),
        }
    }
}

impl McpConfigFile {
    /// Looks up a server by id.
    #[must_use]
    pub fn server(&self, id: &str) -> Option<&McpServerConfig> {
        self.servers.iter().find(|s| s.id == id)
    }

    /// Validates every server and checks that ids are unique.
    ///
    /// # Errors
    ///
    /// Returns the first validation error of any server, or
    /// [`McpError::InvalidConfig`] for duplicate ids.
    pub fn validate(&self) -> Result<(), McpError> {
        let mut seen = BTreeSet::new();
        for server in &self.servers {
            server.validate()?;
            if !seen.insert(server.id.as_str()) {
                return Err(McpError::InvalidConfig(format!(
                    "duplicate server id {}",
                    server.id
                )));
            }
        }
        Ok(())
    }

    /// Parses and validates a JSON document.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::InvalidConfig`] for malformed JSON or unknown
    /// fields, plus any error from [`Self::validate`].
    pub fn from_json_str(json: &str) -> Result<Self, McpError> {
        let file: Self = serde_json::from_str(json).map_err(|e| {
            McpError::InvalidConfig(format!(
                "malformed {MCP_CONFIG_FILE_NAME} at line {} column {}: {}",
                e.line(),
                e.column(),
                describe_json_error(&e)
            ))
        })?;
        file.validate()?;
        Ok(file)
    }

    /// Validates and serializes the config as pretty JSON.
    ///
    /// # Errors
    ///
    /// Returns any error from [`Self::validate`], or
    /// [`McpError::InvalidConfig`] if serialization fails.
    pub fn to_json_string(&self) -> Result<String, McpError> {
        self.validate()?;
        serde_json::to_string_pretty(self)
            .map_err(|e| McpError::InvalidConfig(format!("failed to serialize config: {e}")))
    }

    /// Loads and validates the config at `path`; a missing file yields an empty config.
    ///
    /// This performs small blocking file I/O; call it from
    /// `tokio::task::spawn_blocking` when on an async runtime thread.
    ///
    /// # Errors
    ///
    /// Returns [`McpError::InvalidConfig`] if the file cannot be read or
    /// parsed, plus any error from [`Self::validate`].
    pub fn load(path: &Path) -> Result<Self, McpError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_json_str(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(McpError::InvalidConfig(format!(
                "failed to read {}: {e}",
                path.display()
            ))),
        }
    }

    /// Validates and atomically writes the config to `path` (temp file + rename),
    /// creating parent directories as needed. An invalid config never
    /// overwrites the existing file.
    ///
    /// This performs small blocking file I/O; call it from
    /// `tokio::task::spawn_blocking` when on an async runtime thread.
    ///
    /// # Errors
    ///
    /// Returns any error from [`Self::validate`], or
    /// [`McpError::InvalidConfig`] if the file cannot be written.
    pub fn save(&self, path: &Path) -> Result<(), McpError> {
        let json = self.to_json_string()?;
        let io_err = |e: std::io::Error| {
            McpError::InvalidConfig(format!("failed to write {}: {e}", path.display()))
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(io_err)?;
            }
        }
        let mut tmp_name = path.as_os_str().to_owned();
        tmp_name.push(".tmp");
        let tmp_path = std::path::PathBuf::from(tmp_name);
        std::fs::write(&tmp_path, json.as_bytes()).map_err(io_err)?;
        std::fs::rename(&tmp_path, path).map_err(|e| {
            // Best effort cleanup; the rename error is what the caller needs.
            let _ = std::fs::remove_file(&tmp_path);
            io_err(e)
        })
    }
}

/// Describes a JSON error without echoing user-supplied values (which might be secrets).
fn describe_json_error(e: &serde_json::Error) -> String {
    let message = e.to_string();
    if message.starts_with("unknown field") || message.starts_with("missing field") {
        // `unknown field `x`, expected ...` only names schema keys, never values.
        message
            .split(" at line ")
            .next()
            .unwrap_or_default()
            .to_owned()
    } else {
        match e.classify() {
            serde_json::error::Category::Io => "i/o error".to_owned(),
            serde_json::error::Category::Syntax => "invalid json syntax".to_owned(),
            serde_json::error::Category::Data => "unexpected value or type".to_owned(),
            serde_json::error::Category::Eof => "unexpected end of file".to_owned(),
        }
    }
}
