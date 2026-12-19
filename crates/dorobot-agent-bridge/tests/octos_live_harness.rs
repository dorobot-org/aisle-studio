#![cfg(unix)]

use dorobot_agent_bridge::transports::octos::discover_local_profiles;
use dorobot_agent_bridge::{
    which_binary, AgentPolicy, BridgeCredentials, ControlSocketServer, EchoTestHandler,
    HostSecurityDispatcher, OctosHarnessClient, OctosHarnessConfig, OctosPermissionProfile,
};
use std::path::PathBuf;
use std::sync::Arc;

/// Live integration test verifying that the real locally installed `octos` binary:
/// 1. Starts with `--instance-data-dir` (no `~/.octos` redb lock contention),
/// 2. Completes `client_hello` -> `permission/profile/set` -> `session/open`,
/// 3. Loads the generated `aisle-studio-mcp/manifest.json` via `OCTOS_SKILLS_PATH`,
/// 4. Spawns the MCP bridge forwarding credentials from process env (zero secrets on disk),
/// 5. Connects to `ControlSocketServer` over the `0600` Unix socket and registers Studio MCP tools.
#[test]
fn live_octos_harness_attaches_studio_mcp_tools_over_control_socket() {
    let Some(octos_bin) = which_binary("octos") else {
        eprintln!("skipping live Octos test: `octos` not found on PATH");
        return;
    };
    let dir = dorobot_agent_bridge::security::short_runtime_dir("octos-live-mcp").unwrap();
    let probe = dorobot_agent_bridge::qualify_runtime(dorobot_agent_bridge::RuntimeKind::Octos, &dir);
    let candidates: Vec<String> = if !probe.live_models.is_empty() {
        probe.live_models.into_iter().map(|(id, _)| id).collect()
    } else {
        discover_local_profiles()
    };
    if candidates.is_empty() {
        eprintln!("skipping live Octos test: no local Octos profiles in ~/.octos/profiles");
        let _ = std::fs::remove_dir_all(dir);
        return;
    }

    let sock = dir.join("ctl.sock");
    let handler = Arc::new(EchoTestHandler::default());
    let dispatcher = Arc::new(HostSecurityDispatcher::new(
        EchoTestHandler::default_registry(),
        AgentPolicy::PreviewFirst,
        handler,
    ));
    let creds = BridgeCredentials::generate(sock, "octos-live-test", 1);
    let _server = ControlSocketServer::start(creds.clone(), dispatcher).unwrap();

    let bridge_exe = PathBuf::from(env!("CARGO_BIN_EXE_aisle-mcp-bridge"));
    let mut connected = None;
    let mut last_err = None;
    for profile_id in &candidates {
        let cfg = OctosHarnessConfig {
            binary: octos_bin.clone(),
            profile_id: profile_id.clone(),
            cwd: dir.clone(),
            permission: OctosPermissionProfile::WorkspaceWrite,
            instance_data_dir: dir.join(format!("octos-runtime-{profile_id}")),
            session_id: OctosHarnessConfig::stable_session_id(profile_id, &dir),
            creds: Some(creds.clone()),
            mcp_bridge_exe: Some(bridge_exe.clone()),
            ack_timeout_ms: 45_000,
        };
        match OctosHarnessClient::connect(cfg) {
            Ok(client) => {
                eprintln!(
                    "connected live Octos profile={profile_id} session={} mcp_tools={}",
                    client.session_id(),
                    client.mcp_tool_count()
                );
                connected = Some(client);
                break;
            }
            Err(err) => {
                eprintln!("profile {profile_id} skipped: {err}");
                last_err = Some(err);
            }
        }
    }
    let client = connected.unwrap_or_else(|| {
        panic!("no local Octos profile booted; candidates={candidates:?}, last_err={last_err:?}")
    });
    assert!(client.is_alive());
    assert!(
        client.mcp_tool_count() >= 4,
        "expected Octos to discover all 4 EchoTestHandler Studio MCP tools via OCTOS_SKILLS_PATH, got {}",
        client.mcp_tool_count()
    );

    client.shutdown();
    let _ = std::fs::remove_dir_all(dir);
}
