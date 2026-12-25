//! `dorobot-agent-bridge` — Pure-Rust stdio agent runtime bridge (`Codex`, `Claude Code`, `Octos`),
//! single-enforcement host MCP bridge (`aisle-mcp-bridge`), security & CAS invariants,
//! and pure `ChatModel` for AISLE Studio (ADR 0003).

pub mod arp_v2;
pub mod harness;
pub mod mcp_bridge;
mod runtime_path;
pub mod security;
pub mod transports;
pub mod types;

pub use harness::{
    load_profile_from_path, resolve_binary, run_prompt_streaming, AgentHarness, AgentRunResult,
    AgentRunSpec, McpAttachment, SandboxMode,
};
pub use mcp_bridge::{
    resolve_ctl_credentials, run_native_ctl_cli, serve_env_mcp_stdio, serve_mcp_stdio,
    ApprovalHook, EchoTestHandler, HostSecurityDispatcher, SocketRequest, SocketRequestKind,
    SocketResponse, ToolHandler, MCP_PROTOCOL_VERSION,
};
#[cfg(unix)]
pub use mcp_bridge::{call_host_socket, ControlSocketServer};
pub use runtime_path::{agent_path, is_executable_file};
pub use security::{
    append_audit_record, apply_sanitized_env, apply_sanitized_env_with_extras, mcp_wire_tool_name,
    sanitized_env, write_owner_only_file, ApprovalGate, AuditRecord, BridgeCredentials,
    ComputeGuard, PendingApproval, ProcessGroupChild, ToolRegistry, APPROVAL_DEFAULT_DENY_SECS,
    DEFAULT_MAX_AUTO_BATCH_TRIALS, DEFAULT_MAX_AUTO_TRIALS_PER_TURN, ENV_AGENT_CAPABILITY,
    ENV_CONTROL_SOCK, ENV_FENCE_GEN, ENV_SESSION_ID, INHERITED_RUNNER_ENV_KEYS,
};
pub use transports::antigravity::{AgyHarnessClient, AgyHarnessConfig};
pub use transports::claude::{ClaudeLaunchConfig, ClaudeTurnRunner};
pub use transports::codex::{CodexHarnessClient, CodexHarnessConfig, CodexSandbox};
pub use transports::octos::{OctosHarnessClient, OctosHarnessConfig, OctosPermissionProfile};
pub use transports::{
    probe_all_runtimes, probe_runtime, qualify_runtime, run_native_turn, run_native_turn_stoppable,
    start_provider_login, which_binary, TurnStop,
};
pub use types::{
    AgentCommand, AgentControllable, AgentError, AgentOrigin, AgentPolicy, ApplyMode,
    ApprovalState, BridgeEvent, ChatItem, ChatModel, CommandResult, LocalAgentProfile,
    PreviewStatus, ProviderProbe, QuestionOption, RuntimeKind, SafetyTier, ToolRunStatus, ToolSpec,
    TurnOutcome, UiInvalidation,
};
