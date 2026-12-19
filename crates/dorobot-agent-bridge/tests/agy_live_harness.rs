#![cfg(unix)]

use dorobot_agent_bridge::transports::antigravity::qualify_agy_native;
use dorobot_agent_bridge::{
    which_binary, AgentPolicy, AgyHarnessClient, AgyHarnessConfig, BridgeCredentials, BridgeEvent,
    ControlSocketServer, EchoTestHandler, HostSecurityDispatcher, TurnOutcome,
};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Duration;

fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write mock script");
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

fn collect_turn(rx: &mpsc::Receiver<BridgeEvent>, timeout: Duration) -> (String, TurnOutcome) {
    let mut text = String::new();
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        if rem.is_zero() {
            panic!("timed out waiting for TurnCompleted; partial text={text:?}");
        }
        match rx.recv_timeout(rem) {
            Ok(BridgeEvent::AssistantDelta { text: d, .. }) => text.push_str(&d),
            Ok(BridgeEvent::AssistantMessage { text: m, .. }) if !m.is_empty() => text = m,
            Ok(BridgeEvent::TurnCompleted { outcome, .. }) => return (text, outcome),
            Ok(_) => {}
            Err(err) => panic!("turn channel ended before TurnCompleted: {err}"),
        }
    }
}

/// Deterministic mock `agy acp --stdio` test verifying:
/// 1. Persistent process & single `session/new` reused across multiple `session/prompt` calls,
/// 2. Official ACP v1 `mcpServers` stdio entry attached on `session/new` and `session/resume`,
/// 3. Interactive `session/request_permission` under `PreviewFirst`,
/// 4. Interactive `elicitation/create` user question + quick-chip option response,
/// 5. Graceful `session/cancel` without killing the persistent process,
/// 6. `session/resume` -> `session/load` -> `session/new` fallback across reconnects.
#[test]
fn mock_agy_harness_persists_session_handles_approvals_questions_cancel_and_resume() {
    let dir = dorobot_agent_bridge::security::short_runtime_dir("agy-mock-harness").unwrap();
    let mock = write_exec_script(
        &dir,
        "mock-agy",
        r#"#!/usr/bin/env python3
import sys, json

session_news = 0
resumes = 0
loads = 0
remembered = ""
pending_prompt_id = None
pending_perm_id = None
pending_elicit_id = None
saw_mcp = False

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def emit_text(sid, text):
    send({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": sid,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text},
            },
        },
    })

active_sid = "agy-mock-1"

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    # Client response to server-initiated permission / elicitation request
    if "method" not in msg and "id" in msg:
        if msg["id"] == pending_perm_id:
            outcome = msg.get("result", {}).get("outcome", {})
            opt = outcome.get("optionId", outcome.get("outcome", "none"))
            emit_text(active_sid, f"perm={opt} remembered={remembered}")
            send({"jsonrpc": "2.0", "id": pending_prompt_id, "result": {"stopReason": "end_turn"}})
            pending_perm_id = None
            pending_prompt_id = None
        elif msg["id"] == pending_elicit_id:
            res = msg.get("result", {})
            val = (res.get("content") or {}).get("robot", "")
            emit_text(active_sid, f"elicit={res.get('action')}:{val} remembered={remembered}")
            send({"jsonrpc": "2.0", "id": pending_prompt_id, "result": {"stopReason": "end_turn"}})
            pending_elicit_id = None
            pending_prompt_id = None
        continue

    method = msg.get("method")
    rid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": rid,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "antigravity", "version": "1.6.1"},
                "agentCapabilities": {"loadSession": True},
            },
        })
    elif method == "session/new":
        session_news += 1
        active_sid = f"agy-mock-{session_news}"
        mcps = params.get("mcpServers") or []
        if any(m.get("name") == "aisle_studio" and "type" not in m for m in mcps):
            saw_mcp = True
        send({
            "jsonrpc": "2.0",
            "id": rid,
            "result": {
                "sessionId": active_sid,
                "configOptions": [
                    {"id": "model", "options": [{"value": "gemini-4-neon"}, {"value": "gemini-4-carbon"}]},
                    {"id": "thought_level", "options": [{"value": "low"}, {"value": "high"}]},
                ],
            },
        })
    elif method == "session/resume":
        sid = params.get("sessionId", "")
        mcps = params.get("mcpServers") or []
        if any(m.get("name") == "aisle_studio" and "type" not in m for m in mcps):
            saw_mcp = True
        if sid == "agy-load-only":
            send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "resume unsupported"}})
        elif sid == "agy-stale-missing":
            send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32004, "message": "session not found"}})
        else:
            resumes += 1
            active_sid = sid
            send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid}})
    elif method == "session/load":
        sid = params.get("sessionId", "")
        if sid == "agy-load-only":
            loads += 1
            active_sid = sid
            send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid}})
        else:
            send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32004, "message": "session not found"}})
    elif method in ("session/set_config_option", "session/set_model"):
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method == "session/prompt":
        prompt = params["prompt"][0]["text"]
        if prompt.startswith("REMEMBER:"):
            remembered = prompt.split(":", 1)[1].strip()
            emit_text(active_sid, f"stored {remembered} news={session_news} mcp={saw_mcp}")
            send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
        elif prompt == "RECALL":
            emit_text(active_sid, f"recalled {remembered} news={session_news} resumes={resumes} loads={loads} mcp={saw_mcp}")
            send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
        elif prompt == "NEED_STUDIO_MCP_PERM":
            pending_prompt_id = rid
            pending_perm_id = "agy-perm-studio-mcp"
            send({
                "jsonrpc": "2.0",
                "id": pending_perm_id,
                "method": "session/request_permission",
                "params": {
                    "sessionId": active_sid,
                    "toolCall": {
                        "name": "call_mcp_tool",
                        "title": "MCP Tool scene_get_state",
                        "rawInput": {
                            "ServerName": "aisle_studio",
                            "ToolName": "scene_get_state",
                            "Arguments": {},
                        },
                    },
                    "options": [
                        {"optionId": "allow_once", "kind": "allow_once", "name": "Allow once"},
                        {"optionId": "reject_once", "kind": "reject_once", "name": "Reject"},
                    ],
                },
            })
        elif prompt == "NEED_PERMISSION":
            pending_prompt_id = rid
            pending_perm_id = "agy-perm-1"
            send({
                "jsonrpc": "2.0",
                "id": pending_perm_id,
                "method": "session/request_permission",
                "params": {
                    "sessionId": active_sid,
                    "toolCall": {"name": "run_command", "title": "Run shell check", "rawInput": {"cmd": "ls"}},
                    "options": [
                        {"optionId": "allow_once", "kind": "allow_once", "name": "Allow once"},
                        {"optionId": "reject_once", "kind": "reject_once", "name": "Reject"},
                    ],
                },
            })
        elif prompt == "NEED_ELICITATION":
            pending_prompt_id = rid
            pending_elicit_id = "agy-elicit-1"
            send({
                "jsonrpc": "2.0",
                "id": pending_elicit_id,
                "method": "elicitation/create",
                "params": {
                    "message": "Choose target robot?",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {
                            "robot": {"type": "string", "enum": ["Adora Nano", "Unitree G1"]},
                        },
                    },
                },
            })
        elif prompt == "WAIT_CANCEL":
            pending_prompt_id = rid
    elif method == "session/cancel":
        if pending_prompt_id is not None:
            send({"jsonrpc": "2.0", "id": pending_prompt_id, "result": {"stopReason": "cancelled"}})
            pending_prompt_id = None
"#,
    );

    let creds = BridgeCredentials::generate(dir.join("ctl.sock"), "agy-mock-sess", 1);
    let cfg = AgyHarnessConfig {
        binary: mock.clone(),
        cwd: dir.clone(),
        model: Some("gemini-4-neon".into()),
        effort: Some("high".into()),
        policy: AgentPolicy::PreviewFirst,
        yolo: false,
        resume_session_id: None,
        creds: Some(creds.clone()),
        mcp_bridge_exe: Some(PathBuf::from(env!("CARGO_BIN_EXE_aisle-mcp-bridge"))),
        mcp_bridge_args: vec!["--standalone-echo".into()],
        ack_timeout_ms: 10_000,
    };

    let client = AgyHarnessClient::connect(cfg.clone()).expect("connect mock agy harness");
    assert_eq!(client.session_id(), "agy-mock-1");
    assert!(!client.was_resumed());
    assert!(client.mcp_attached());

    // Turn 1: store state inside persistent process.
    let (tx1, rx1) = mpsc::channel();
    client
        .start_turn(
            "REMEMBER: TITAN-88".into(),
            cfg.model.clone(),
            cfg.effort.clone(),
            tx1,
            Arc::new(|| {}),
        )
        .expect("turn 1");
    let (reply1, out1) = collect_turn(&rx1, Duration::from_secs(5));
    assert_eq!(out1, TurnOutcome::Completed);
    assert!(
        reply1.contains("stored TITAN-88 news=1 mcp=True"),
        "reply1={reply1}"
    );

    // Turn 2: recall state WITHOUT re-spawning or calling session/new again.
    let (tx2, rx2) = mpsc::channel();
    client
        .start_turn(
            "RECALL".into(),
            cfg.model.clone(),
            cfg.effort.clone(),
            tx2,
            Arc::new(|| {}),
        )
        .expect("turn 2");
    let (reply2, out2) = collect_turn(&rx2, Duration::from_secs(5));
    assert_eq!(out2, TurnOutcome::Completed);
    assert!(
        reply2.contains("recalled TITAN-88 news=1"),
        "reply2={reply2}"
    );

    // Turn 2b: `session/request_permission` for AISLE Studio's own MCP server auto-accepts
    // without blocking on a redundant ACP modal (HostSecurityDispatcher enforces Studio policy).
    let (tx2b, rx2b) = mpsc::channel();
    client
        .start_turn(
            "NEED_STUDIO_MCP_PERM".into(),
            cfg.model.clone(),
            cfg.effort.clone(),
            tx2b,
            Arc::new(|| {}),
        )
        .expect("turn 2b");
    let (reply2b, out2b) = collect_turn(&rx2b, Duration::from_secs(5));
    assert_eq!(out2b, TurnOutcome::Completed);
    assert!(
        reply2b.contains("perm=allow_once remembered=TITAN-88"),
        "expected studio MCP permission to auto-accept; reply2b={reply2b}"
    );

    // Turn 3: interactive `session/request_permission` under PreviewFirst.
    let (tx3, rx3) = mpsc::channel();
    client
        .start_turn(
            "NEED_PERMISSION".into(),
            cfg.model.clone(),
            cfg.effort.clone(),
            tx3,
            Arc::new(|| {}),
        )
        .expect("turn 3");
    let perm_id = match rx3.recv_timeout(Duration::from_secs(5)).expect("perm ev") {
        BridgeEvent::ApprovalRequested { id, title, .. } => {
            assert!(!title.contains("(accept)") && !title.contains("(decline)"));
            id
        }
        other => panic!("expected interactive ApprovalRequested, got {other:?}"),
    };
    client
        .respond_approval(perm_id, true)
        .expect("respond approval allow_once");
    let (reply3, out3) = collect_turn(&rx3, Duration::from_secs(5));
    assert_eq!(out3, TurnOutcome::Completed);
    assert!(
        reply3.contains("perm=allow_once remembered=TITAN-88"),
        "reply3={reply3}"
    );

    // Turn 4: interactive `elicitation/create` -> QuestionRequested -> respond_question.
    let (tx4, rx4) = mpsc::channel();
    client
        .start_turn(
            "NEED_ELICITATION".into(),
            cfg.model.clone(),
            cfg.effort.clone(),
            tx4,
            Arc::new(|| {}),
        )
        .expect("turn 4");
    let q_id = match rx4.recv_timeout(Duration::from_secs(5)).expect("elicit ev") {
        BridgeEvent::QuestionRequested {
            id, title, options, ..
        } => {
            assert!(title.contains("Choose target robot?"), "title={title}");
            assert_eq!(options.len(), 2);
            id
        }
        other => panic!("expected QuestionRequested, got {other:?}"),
    };
    client
        .respond_question(q_id, vec!["Adora Nano".into()], None)
        .expect("respond elicitation");
    let (reply4, out4) = collect_turn(&rx4, Duration::from_secs(5));
    assert_eq!(out4, TurnOutcome::Completed);
    assert!(
        reply4.contains("elicit=accept:Adora Nano remembered=TITAN-88"),
        "reply4={reply4}"
    );

    // Turn 5: graceful `session/cancel` keeps persistent process alive.
    let (tx5, rx5) = mpsc::channel();
    client
        .start_turn(
            "WAIT_CANCEL".into(),
            cfg.model.clone(),
            cfg.effort.clone(),
            tx5,
            Arc::new(|| {}),
        )
        .expect("turn 5");
    client.interrupt_turn().expect("session/cancel");
    let (_, out5) = collect_turn(&rx5, Duration::from_secs(5));
    assert_eq!(out5, TurnOutcome::Interrupted);
    assert!(client.is_alive(), "cancel must keep persistent process alive");

    // Turn 6: still works on the same session after cancel!
    let (tx6, rx6) = mpsc::channel();
    client
        .start_turn(
            "RECALL".into(),
            cfg.model.clone(),
            cfg.effort.clone(),
            tx6,
            Arc::new(|| {}),
        )
        .expect("turn 6");
    let (reply6, out6) = collect_turn(&rx6, Duration::from_secs(5));
    assert_eq!(out6, TurnOutcome::Completed);
    assert!(
        reply6.contains("recalled TITAN-88 news=1"),
        "reply6={reply6}"
    );
    let saved_sid = client.session_id().to_owned();
    client.shutdown();

    // Simulated restart: resume existing session via `session/resume`.
    let mut cfg_resume = cfg.clone();
    cfg_resume.resume_session_id = Some(saved_sid.clone());
    let resumed_client = AgyHarnessClient::connect(cfg_resume).expect("resume mock agy");
    assert_eq!(resumed_client.session_id(), saved_sid);
    assert!(resumed_client.was_resumed());
    resumed_client.shutdown();

    // Simulated restart where `session/resume` is unsupported -> falls back to `session/load`.
    let mut cfg_load = cfg.clone();
    cfg_load.resume_session_id = Some("agy-load-only".into());
    let loaded_client = AgyHarnessClient::connect(cfg_load).expect("load fallback mock agy");
    assert_eq!(loaded_client.session_id(), "agy-load-only");
    assert!(loaded_client.was_resumed());
    loaded_client.shutdown();

    // Simulated restart with stale/missing session ID -> falls back cleanly to `session/new`.
    let mut cfg_stale = cfg;
    cfg_stale.resume_session_id = Some("agy-stale-missing".into());
    let fallback_client = AgyHarnessClient::connect(cfg_stale).expect("fallback to session/new");
    assert_eq!(fallback_client.session_id(), "agy-mock-1");
    assert!(!fallback_client.was_resumed());
    fallback_client.shutdown();

    let _ = std::fs::remove_dir_all(dir);
}

/// Live integration test verifying that the real locally installed `agy` CLI:
/// 1. Passes `qualify_agy_native` (`initialize` ACP v1, version >= 1.5.16, `session/new` models),
/// 2. Connects via `AgyHarnessClient` with `aisle_studio` stdio MCP bridge attached over `0600` socket,
/// 3. Reconnects cleanly (`session/resume` / `session/load` / fallback).
#[test]
fn live_agy_harness_qualifies_and_connects_with_mcp() {
    let Some(agy_bin) = which_binary("agy") else {
        eprintln!("skipping live Antigravity test: `agy` not found on PATH");
        return;
    };
    let dir = dorobot_agent_bridge::security::short_runtime_dir("agy-live-mcp").unwrap();
    let (auth_ok, account_label, detail, models) =
        qualify_agy_native(&agy_bin, &dir).expect("qualify_agy_native");
    if !auth_ok {
        eprintln!(
            "skipping live Antigravity MCP connect test: `agy` installed but not signed in ({detail:?})"
        );
        let _ = std::fs::remove_dir_all(dir);
        return;
    }
    assert!(
        account_label.is_some(),
        "expected verified agy qualification to report account_label, detail={detail:?}"
    );
    assert!(!models.is_empty(), "expected live agy models, got empty");
    eprintln!("live agy qualified: label={account_label:?} detail={detail:?} models={models:?}");

    let sock = dir.join("ctl.sock");
    let handler = Arc::new(EchoTestHandler::default());
    let dispatcher = Arc::new(HostSecurityDispatcher::new(
        EchoTestHandler::default_registry(),
        AgentPolicy::PreviewFirst,
        handler,
    ));
    let creds = BridgeCredentials::generate(sock, "agy-live-test", 1);
    let _server = ControlSocketServer::start(creds.clone(), dispatcher).unwrap();

    let bridge_exe = PathBuf::from(env!("CARGO_BIN_EXE_aisle-mcp-bridge"));
    let cfg = AgyHarnessConfig {
        binary: agy_bin.clone(),
        cwd: dir.clone(),
        model: models.first().map(|(id, _)| id.clone()),
        effort: Some("low".into()),
        policy: AgentPolicy::PreviewFirst,
        yolo: false,
        resume_session_id: None,
        creds: Some(creds.clone()),
        mcp_bridge_exe: Some(bridge_exe),
        mcp_bridge_args: vec![],
        ack_timeout_ms: 60_000,
    };

    let client = AgyHarnessClient::connect(cfg.clone()).expect("connect live agy harness");
    assert!(client.is_alive());
    assert!(client.mcp_attached());
    let sid = client.session_id().to_owned();
    assert!(!sid.is_empty());
    // Verify Antigravity actually registered our MCP tools (non-empty schemas — dots rejected!).
    if let Some(home) = std::env::var_os("HOME") {
        let mcp_dir = PathBuf::from(home).join(".gemini/antigravity-cli/mcp/aisle_studio");
        if mcp_dir.is_dir() {
            let registered: Vec<String> = std::fs::read_dir(&mcp_dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            eprintln!("live agy registered MCP tool schemas: {registered:?}");
            assert!(
                registered.iter().any(|f| f.contains("studio_echo")),
                "expected Antigravity to register studio_echo MCP tool, found {registered:?}"
            );
        }
    }
    eprintln!(
        "live agy connected: session_id={} mcp_attached={}",
        sid,
        client.mcp_attached()
    );
    client.shutdown();

    let mut cfg_resume = cfg;
    cfg_resume.resume_session_id = Some(sid);
    let client2 = AgyHarnessClient::connect(cfg_resume).expect("reconnect live agy harness");
    assert!(client2.is_alive());
    assert!(client2.mcp_attached());
    eprintln!(
        "live agy reconnected: session_id={} resumed={}",
        client2.session_id(),
        client2.was_resumed()
    );
    client2.shutdown();

    let _ = std::fs::remove_dir_all(dir);
}

/// Live end-to-end LLM test proving true native Antigravity (`agy acp --stdio`) multi-turn memory
/// across TWO turns on the same persistent session AND across a simulated app restart
/// (`session/resume`), with ZERO prompt history injection.
/// Run explicitly with:
/// `cargo test -p dorobot-agent-bridge --test agy_live_harness -- --ignored --nocapture`
#[test]
#[ignore]
fn live_agy_harness_multi_turn_and_restart_memory() {
    let agy_bin = which_binary("agy").expect("`agy` CLI required");
    let dir = dorobot_agent_bridge::security::short_runtime_dir("agy-live-mem").unwrap();
    let sock = dir.join("ctl.sock");
    let handler = Arc::new(EchoTestHandler::default());
    let dispatcher = Arc::new(HostSecurityDispatcher::new(
        EchoTestHandler::default_registry(),
        AgentPolicy::PreviewFirst,
        handler,
    ));
    let creds = BridgeCredentials::generate(sock, "agy-mem-test", 1);
    let _server = ControlSocketServer::start(creds.clone(), dispatcher).unwrap();

    let bridge_exe = PathBuf::from(env!("CARGO_BIN_EXE_aisle-mcp-bridge"));
    let cfg = AgyHarnessConfig {
        binary: agy_bin,
        cwd: dir.clone(),
        model: None,
        effort: Some("low".into()),
        policy: AgentPolicy::PreviewFirst,
        yolo: false,
        resume_session_id: None,
        creds: Some(creds),
        mcp_bridge_exe: Some(bridge_exe),
        mcp_bridge_args: vec![],
        ack_timeout_ms: 90_000,
    };

    let client = AgyHarnessClient::connect(cfg.clone()).expect("connect live agy");
    let sid = client.session_id().to_owned();
    eprintln!("live agy memory test session_id={sid}");

    // Turn 1: plant a secret token inside the live session.
    let (tx1, rx1) = mpsc::channel();
    client
        .start_turn(
            "Remember the exact codeword `VELA-9173`. Reply only with OK.".into(),
            None,
            Some("low".into()),
            tx1,
            Arc::new(|| {}),
        )
        .expect("turn 1");
    let (r1, o1) = collect_turn(&rx1, Duration::from_secs(90));
    eprintln!("turn 1 ({o1:?}): {r1}");
    assert_eq!(o1, TurnOutcome::Completed);

    // Turn 2: recall on the same persistent session with ZERO prompt history injected.
    let (tx2, rx2) = mpsc::channel();
    client
        .start_turn(
            "What exact codeword did I ask you to remember? Reply with only the codeword.".into(),
            None,
            Some("low".into()),
            tx2,
            Arc::new(|| {}),
        )
        .expect("turn 2");
    let (r2, o2) = collect_turn(&rx2, Duration::from_secs(90));
    eprintln!("turn 2 ({o2:?}): {r2}");
    assert_eq!(o2, TurnOutcome::Completed);
    assert!(
        r2.contains("VELA-9173"),
        "expected persistent agy session to recall VELA-9173, got: {r2}"
    );
    client.shutdown();

    // Simulated restart: resume same session via `session/resume` / `session/load`.
    let mut cfg_resume = cfg;
    cfg_resume.resume_session_id = Some(sid.clone());
    let client2 = AgyHarnessClient::connect(cfg_resume).expect("resume live agy after restart");
    assert_eq!(client2.session_id(), sid);
    assert!(
        client2.was_resumed(),
        "expected session/resume or session/load to succeed after restart"
    );

    // Turn 3: recall again after restart with ZERO prompt history injected.
    let (tx3, rx3) = mpsc::channel();
    client2
        .start_turn(
            "Repeat the codeword from earlier in this session. Reply with only the codeword.".into(),
            None,
            Some("low".into()),
            tx3,
            Arc::new(|| {}),
        )
        .expect("turn 3");
    let (r3, o3) = collect_turn(&rx3, Duration::from_secs(90));
    eprintln!("turn 3 after restart ({o3:?}): {r3}");
    assert_eq!(o3, TurnOutcome::Completed);
    assert!(
        r3.contains("VELA-9173"),
        "expected resumed agy session to recall VELA-9173 after restart, got: {r3}"
    );
    client2.shutdown();

    let _ = std::fs::remove_dir_all(dir);
}
