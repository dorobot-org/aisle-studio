#![cfg(unix)]

use dorobot_agent_bridge::{
    which_binary, AgentPolicy, BridgeCredentials, BridgeEvent, CodexHarnessClient,
    CodexHarnessConfig, CodexSandbox, ControlSocketServer, EchoTestHandler, HostSecurityDispatcher,
    TurnOutcome,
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

/// Deterministic mock `codex app-server` test verifying:
/// 1. Persistent process & single `thread/start` reused across multiple `turn/start` calls,
/// 2. `mcpServerStatus/list` tool counting for `aisle_studio`,
/// 3. Interactive approval under `PreviewFirst` (`ApprovalRequested` -> `respond_approval` -> `accept`),
/// 4. Graceful `turn/interrupt` without killing the persistent process,
/// 5. `thread/resume` across a fresh `CodexHarnessClient::connect` (and fallback to `thread/start`).
#[test]
fn mock_codex_harness_persists_thread_handles_approvals_interrupt_and_resume() {
    let dir = dorobot_agent_bridge::security::short_runtime_dir("codex-mock-harness").unwrap();
    let mock = write_exec_script(
        &dir,
        "mock-codex",
        r#"#!/usr/bin/env python3
import sys, json

thread_starts = 0
resumes = 0
turn_n = 0
pending_approval_id = None
pending_question_id = None
pending_turn_id = None
remembered = ""
steered_notes = []

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    # Response from client to our server-initiated approval / user-input request
    if "method" not in msg and "id" in msg:
        if msg["id"] == pending_approval_id:
            dec = msg.get("result", {}).get("decision", "decline")
            send({"jsonrpc": "2.0", "method": "item/completed", "params": {"turnId": pending_turn_id, "item": {"type": "agentMessage", "text": f"approval={dec} remembered={remembered}"}}})
            send({"jsonrpc": "2.0", "method": "turn/completed", "params": {"turn": {"id": pending_turn_id, "status": "completed"}}})
            pending_approval_id = None
            pending_turn_id = None
        elif msg["id"] == pending_question_id:
            answers = msg.get("result", {}).get("answers", {})
            chosen = answers.get("q_robot", {}).get("answers", [])
            send({"jsonrpc": "2.0", "method": "item/completed", "params": {"turnId": pending_turn_id, "item": {"type": "agentMessage", "text": f"question_answers={','.join(chosen)} remembered={remembered}"}}})
            send({"jsonrpc": "2.0", "method": "turn/completed", "params": {"turn": {"id": pending_turn_id, "status": "completed"}}})
            pending_question_id = None
            pending_turn_id = None
        continue

    method = msg.get("method")
    rid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"userAgent": "mock-codex/1.0"}})
    elif method == "initialized":
        pass
    elif method == "thread/start":
        thread_starts += 1
        send({"jsonrpc": "2.0", "id": rid, "result": {"thread": {"id": f"thr-mock-{thread_starts}"}}})
    elif method == "thread/resume":
        tid = params.get("threadId", "")
        if tid == "thr-stale-missing":
            send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32004, "message": "thread not found"}})
        else:
            resumes += 1
            send({"jsonrpc": "2.0", "id": rid, "result": {"thread": {"id": tid}}})
    elif method == "mcpServerStatus/list":
        send({"jsonrpc": "2.0", "id": rid, "result": {"data": [{"name": "aisle_studio", "tools": {"scene.get_state": {}, "scene.patch": {}, "task.bind_scene": {}, "run.start_simulation": {}}}]}})
    elif method == "turn/start":
        turn_n += 1
        tid = f"turn-{turn_n}"
        prompt = params["input"][0]["text"]
        send({"jsonrpc": "2.0", "id": rid, "result": {"turn": {"id": tid}}})
        send({"jsonrpc": "2.0", "method": "turn/started", "params": {"turn": {"id": tid}}})
        if prompt.startswith("REMEMBER:"):
            remembered = prompt.split(":", 1)[1].strip()
            send({"jsonrpc": "2.0", "method": "item/completed", "params": {"turnId": tid, "item": {"type": "agentMessage", "text": f"stored {remembered} starts={thread_starts}"}}})
            send({"jsonrpc": "2.0", "method": "turn/completed", "params": {"turn": {"id": tid, "status": "completed"}}})
        elif prompt == "RECALL":
            send({"jsonrpc": "2.0", "method": "item/completed", "params": {"turnId": tid, "item": {"type": "agentMessage", "text": f"recalled {remembered} starts={thread_starts} resumes={resumes}"}}})
            send({"jsonrpc": "2.0", "method": "turn/completed", "params": {"turn": {"id": tid, "status": "completed"}}})
        elif prompt == "NEED_APPROVAL":
            pending_approval_id = "srv-appr-1"
            pending_turn_id = tid
            send({"jsonrpc": "2.0", "id": pending_approval_id, "method": "item/commandExecution/requestApproval", "params": {"command": "echo hi", "reason": "test"}})
        elif prompt == "NEED_QUESTION":
            pending_question_id = "srv-q-1"
            pending_turn_id = tid
            send({"jsonrpc": "2.0", "id": pending_question_id, "method": "item/tool/requestUserInput", "params": {"questions": [{"id": "q_robot", "header": "Robot choice", "question": "Pick target robot?", "options": [{"label": "Adora Nano", "description": "Desktop"}, {"label": "Unitree G1", "description": "Humanoid"}]}]}})
        elif prompt == "WAIT_STEER":
            pending_turn_id = tid
        elif prompt == "WAIT_INTERRUPT":
            pending_turn_id = tid
    elif method == "turn/steer":
        steer_text = params["input"][0]["text"]
        steered_notes.append(steer_text)
        tid = params.get("expectedTurnId") or pending_turn_id or "turn-steer"
        send({"jsonrpc": "2.0", "id": rid, "result": {"turnId": tid}})
        send({"jsonrpc": "2.0", "method": "item/completed", "params": {"turnId": tid, "item": {"type": "agentMessage", "text": f"steered={steer_text} remembered={remembered}"}}})
        send({"jsonrpc": "2.0", "method": "turn/completed", "params": {"turn": {"id": tid, "status": "completed"}}})
        pending_turn_id = None
    elif method == "turn/interrupt":
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
        tid = params.get("turnId") or pending_turn_id or "turn-int"
        send({"jsonrpc": "2.0", "method": "turn/completed", "params": {"turn": {"id": tid, "status": "interrupted"}}})
        pending_turn_id = None
"#,
    );

    let creds = BridgeCredentials::generate(dir.join("ctl.sock"), "mock-sess", 1);
    let cfg = CodexHarnessConfig {
        binary: mock.clone(),
        cwd: dir.clone(),
        model: Some("gpt-5.4".into()),
        reasoning_effort: Some("medium".into()),
        sandbox: CodexSandbox::ReadOnly,
        policy: AgentPolicy::PreviewFirst,
        resume_thread_id: None,
        creds: Some(creds.clone()),
        mcp_bridge_exe: Some(PathBuf::from(env!("CARGO_BIN_EXE_aisle-mcp-bridge"))),
        mcp_bridge_args: vec!["--standalone-echo".into()],
        ack_timeout_ms: 10_000,
    };

    let client = CodexHarnessClient::connect(cfg.clone()).expect("connect mock codex harness");
    assert_eq!(client.thread_id(), "thr-mock-1");
    assert!(!client.was_resumed());
    assert_eq!(client.mcp_tool_count(), 4);

    // Turn 1: store state inside persistent process.
    let (tx1, rx1) = mpsc::channel();
    client
        .start_turn(
            "REMEMBER: ORBIT-42".into(),
            cfg.model.clone(),
            cfg.reasoning_effort.clone(),
            CodexSandbox::ReadOnly,
            tx1,
            Arc::new(|| {}),
        )
        .expect("turn 1");
    let (reply1, out1) = collect_turn(&rx1, Duration::from_secs(5));
    assert_eq!(out1, TurnOutcome::Completed);
    assert!(reply1.contains("stored ORBIT-42 starts=1"), "reply1={reply1}");

    // Turn 2: recall state WITHOUT re-spawning or calling thread/start again.
    let (tx2, rx2) = mpsc::channel();
    client
        .start_turn(
            "RECALL".into(),
            cfg.model.clone(),
            cfg.reasoning_effort.clone(),
            CodexSandbox::ReadOnly,
            tx2,
            Arc::new(|| {}),
        )
        .expect("turn 2");
    let (reply2, out2) = collect_turn(&rx2, Duration::from_secs(5));
    assert_eq!(out2, TurnOutcome::Completed);
    assert!(reply2.contains("recalled ORBIT-42 starts=1"), "reply2={reply2}");

    // Turn 3: interactive approval under PreviewFirst.
    let (tx3, rx3) = mpsc::channel();
    client
        .start_turn(
            "NEED_APPROVAL".into(),
            cfg.model.clone(),
            cfg.reasoning_effort.clone(),
            CodexSandbox::ReadOnly,
            tx3,
            Arc::new(|| {}),
        )
        .expect("turn 3");
    let req_id = match rx3.recv_timeout(Duration::from_secs(5)).expect("approval ev") {
        BridgeEvent::ApprovalRequested { id, title, .. } => {
            assert!(!title.contains("(accept)") && !title.contains("(decline)"));
            id
        }
        other => panic!("expected interactive ApprovalRequested, got {other:?}"),
    };
    client
        .respond_approval(req_id, true)
        .expect("respond approval accept");
    let (reply3, out3) = collect_turn(&rx3, Duration::from_secs(5));
    assert_eq!(out3, TurnOutcome::Completed);
    assert!(reply3.contains("approval=accept remembered=ORBIT-42"), "reply3={reply3}");

    // Turn 3b: interactive `item/tool/requestUserInput` -> QuestionRequested -> respond_question.
    let (tx_q, rx_q) = mpsc::channel();
    client
        .start_turn(
            "NEED_QUESTION".into(),
            cfg.model.clone(),
            cfg.reasoning_effort.clone(),
            CodexSandbox::ReadOnly,
            tx_q,
            Arc::new(|| {}),
        )
        .expect("turn question");
    let q_id = match rx_q.recv_timeout(Duration::from_secs(5)).expect("question ev") {
        BridgeEvent::QuestionRequested {
            id, title, options, ..
        } => {
            assert!(title.contains("Pick target robot?"), "title={title}");
            assert_eq!(options.len(), 2);
            id
        }
        other => panic!("expected QuestionRequested, got {other:?}"),
    };
    client
        .respond_question(q_id, vec!["Unitree G1".into()], None)
        .expect("respond question");
    let (reply_q, out_q) = collect_turn(&rx_q, Duration::from_secs(5));
    assert_eq!(out_q, TurnOutcome::Completed);
    assert!(
        reply_q.contains("question_answers=Unitree G1 remembered=ORBIT-42"),
        "reply_q={reply_q}"
    );

    // Turn 3c: mid-turn `turn/steer` injects guidance without cancelling the running turn.
    let (tx_s, rx_s) = mpsc::channel();
    client
        .start_turn(
            "WAIT_STEER".into(),
            cfg.model.clone(),
            cfg.reasoning_effort.clone(),
            CodexSandbox::ReadOnly,
            tx_s,
            Arc::new(|| {}),
        )
        .expect("turn steer");
    client
        .steer_turn("use 3x3x3cm cubes".into())
        .expect("steer active turn");
    let (reply_s, out_s) = collect_turn(&rx_s, Duration::from_secs(5));
    assert_eq!(out_s, TurnOutcome::Completed);
    assert!(
        reply_s.contains("steered=use 3x3x3cm cubes remembered=ORBIT-42"),
        "reply_s={reply_s}"
    );

    // Turn 4: graceful turn/interrupt keeps the persistent process & thread alive.
    let (tx4, rx4) = mpsc::channel();
    client
        .start_turn(
            "WAIT_INTERRUPT".into(),
            cfg.model.clone(),
            cfg.reasoning_effort.clone(),
            CodexSandbox::ReadOnly,
            tx4,
            Arc::new(|| {}),
        )
        .expect("turn 4");
    client.interrupt_turn().expect("turn/interrupt");
    let (_, out4) = collect_turn(&rx4, Duration::from_secs(5));
    assert_eq!(out4, TurnOutcome::Interrupted);
    assert!(client.is_alive(), "interrupt must keep persistent process alive");

    // Turn 5: still works on the same thread after interrupt!
    let (tx5, rx5) = mpsc::channel();
    client
        .start_turn(
            "RECALL".into(),
            cfg.model.clone(),
            cfg.reasoning_effort.clone(),
            CodexSandbox::ReadOnly,
            tx5,
            Arc::new(|| {}),
        )
        .expect("turn 5");
    let (reply5, out5) = collect_turn(&rx5, Duration::from_secs(5));
    assert_eq!(out5, TurnOutcome::Completed);
    assert!(reply5.contains("recalled ORBIT-42 starts=1"), "reply5={reply5}");
    let saved_tid = client.thread_id().to_owned();
    client.shutdown();

    // Simulated restart: resume existing thread via `thread/resume`.
    let mut cfg_resume = cfg.clone();
    cfg_resume.resume_thread_id = Some(saved_tid.clone());
    let resumed_client = CodexHarnessClient::connect(cfg_resume).expect("resume mock codex");
    assert_eq!(resumed_client.thread_id(), saved_tid);
    assert!(resumed_client.was_resumed());
    resumed_client.shutdown();

    // Simulated restart with stale/missing thread ID falls back cleanly to `thread/start`.
    let mut cfg_stale = cfg;
    cfg_stale.resume_thread_id = Some("thr-stale-missing".into());
    let fallback_client = CodexHarnessClient::connect(cfg_stale).expect("fallback to thread/start");
    assert_eq!(fallback_client.thread_id(), "thr-mock-1");
    assert!(!fallback_client.was_resumed());
    fallback_client.shutdown();

    let _ = std::fs::remove_dir_all(dir);
}

/// Live integration test verifying that the real locally installed `codex` binary:
/// 1. Starts `codex app-server --listen stdio://` with `aisle_studio` MCP bridge injected,
/// 2. Connects to `ControlSocketServer` over the `0600` Unix socket and registers Studio MCP tools,
/// 3. Starts a persistent thread (`ephemeral: false`) and resumes it across a reconnect (`thread/resume`).
#[test]
fn live_codex_harness_attaches_studio_mcp_and_resumes_thread() {
    let Some(codex_bin) = which_binary("codex") else {
        eprintln!("skipping live Codex test: `codex` not found on PATH");
        return;
    };
    let dir = dorobot_agent_bridge::security::short_runtime_dir("codex-live-mcp").unwrap();
    let sock = dir.join("ctl.sock");
    let handler = Arc::new(EchoTestHandler::default());
    let dispatcher = Arc::new(HostSecurityDispatcher::new(
        EchoTestHandler::default_registry(),
        AgentPolicy::PreviewFirst,
        handler,
    ));
    let creds = BridgeCredentials::generate(sock, "codex-live-test", 1);
    let _server = ControlSocketServer::start(creds.clone(), dispatcher).unwrap();

    let bridge_exe = PathBuf::from(env!("CARGO_BIN_EXE_aisle-mcp-bridge"));
    let cfg = CodexHarnessConfig {
        binary: codex_bin.clone(),
        cwd: dir.clone(),
        model: None,
        reasoning_effort: Some("low".into()),
        sandbox: CodexSandbox::ReadOnly,
        policy: AgentPolicy::PreviewFirst,
        resume_thread_id: None,
        creds: Some(creds.clone()),
        mcp_bridge_exe: Some(bridge_exe.clone()),
        mcp_bridge_args: vec![],
        ack_timeout_ms: 60_000,
    };

    let client = CodexHarnessClient::connect(cfg.clone()).expect("connect live Codex harness");
    assert!(client.is_alive());
    let thread_id = client.thread_id().to_owned();
    assert!(!thread_id.is_empty());
    assert!(
        client.mcp_tool_count() >= 4,
        "expected Codex to discover all 4 EchoTestHandler Studio MCP tools, got {}",
        client.mcp_tool_count()
    );
    eprintln!(
        "live Codex connected: thread_id={} mcp_tools={}",
        thread_id,
        client.mcp_tool_count()
    );
    client.shutdown();

    // Note: Codex persists a thread rollout file once at least one turn has been recorded or
    // thread metadata exists; reconnect validates either clean resume or safe fallback.
    let mut cfg_resume = cfg;
    cfg_resume.resume_thread_id = Some(thread_id.clone());
    let client2 = CodexHarnessClient::connect(cfg_resume).expect("reconnect live Codex harness");
    assert!(client2.is_alive());
    assert!(client2.mcp_tool_count() >= 4);
    eprintln!(
        "live Codex reconnected: thread_id={} resumed={} mcp_tools={}",
        client2.thread_id(),
        client2.was_resumed(),
        client2.mcp_tool_count()
    );
    client2.shutdown();

    let _ = std::fs::remove_dir_all(dir);
}

/// Live end-to-end LLM test proving true native Codex multi-turn memory across TWO turns on the
/// same persistent thread AND across a simulated app restart (`thread/resume`), with ZERO prompt
/// history injection. Run explicitly with:
/// `cargo test -p dorobot-agent-bridge --test codex_live_harness -- --ignored --nocapture`
#[test]
#[ignore]
fn live_codex_harness_multi_turn_and_restart_memory() {
    let codex_bin = which_binary("codex").expect("`codex` CLI required");
    let dir = dorobot_agent_bridge::security::short_runtime_dir("codex-live-mem").unwrap();
    let sock = dir.join("ctl.sock");
    let handler = Arc::new(EchoTestHandler::default());
    let dispatcher = Arc::new(HostSecurityDispatcher::new(
        EchoTestHandler::default_registry(),
        AgentPolicy::PreviewFirst,
        handler,
    ));
    let creds = BridgeCredentials::generate(sock, "codex-mem-test", 1);
    let _server = ControlSocketServer::start(creds.clone(), dispatcher).unwrap();

    let bridge_exe = PathBuf::from(env!("CARGO_BIN_EXE_aisle-mcp-bridge"));
    let cfg = CodexHarnessConfig {
        binary: codex_bin,
        cwd: dir.clone(),
        model: None,
        reasoning_effort: Some("low".into()),
        sandbox: CodexSandbox::ReadOnly,
        policy: AgentPolicy::PreviewFirst,
        resume_thread_id: None,
        creds: Some(creds),
        mcp_bridge_exe: Some(bridge_exe),
        mcp_bridge_args: vec![],
        ack_timeout_ms: 60_000,
    };

    let client = CodexHarnessClient::connect(cfg.clone()).expect("connect live Codex");
    assert!(client.mcp_tool_count() >= 4);
    let thread_id = client.thread_id().to_owned();

    // Turn 1: give Codex a unique codeword.
    let (tx1, rx1) = mpsc::channel();
    client
        .start_turn(
            "Remember this exact codeword for our next turn: NEBULA-7429. Reply with only OK.".into(),
            None,
            Some("low".into()),
            CodexSandbox::ReadOnly,
            tx1,
            Arc::new(|| {}),
        )
        .expect("turn 1");
    let (r1, o1) = collect_turn(&rx1, Duration::from_secs(90));
    eprintln!("Turn 1 ({o1:?}): {r1:?}");
    assert_eq!(o1, TurnOutcome::Completed);

    // Turn 2: same persistent thread, ZERO history in prompt!
    let (tx2, rx2) = mpsc::channel();
    client
        .start_turn(
            "What exact codeword did I just ask you to remember? Reply with only the codeword.".into(),
            None,
            Some("low".into()),
            CodexSandbox::ReadOnly,
            tx2,
            Arc::new(|| {}),
        )
        .expect("turn 2");
    let (r2, o2) = collect_turn(&rx2, Duration::from_secs(90));
    eprintln!("Turn 2 ({o2:?}): {r2:?}");
    assert_eq!(o2, TurnOutcome::Completed);
    assert!(r2.contains("NEBULA-7429"), "expected native multi-turn recall, got: {r2:?}");
    client.shutdown();

    // Turn 3: brand-new Codex process resuming the saved thread_id (simulating app restart)!
    let mut cfg_resume = cfg;
    cfg_resume.resume_thread_id = Some(thread_id.clone());
    let client2 = CodexHarnessClient::connect(cfg_resume).expect("resume live Codex thread");
    assert!(client2.was_resumed(), "expected thread/resume to succeed for {thread_id}");
    assert_eq!(client2.thread_id(), thread_id);
    let (tx3, rx3) = mpsc::channel();
    client2
        .start_turn(
            "Repeat the codeword one more time. Reply with only the codeword.".into(),
            None,
            Some("low".into()),
            CodexSandbox::ReadOnly,
            tx3,
            Arc::new(|| {}),
        )
        .expect("turn 3");
    let (r3, o3) = collect_turn(&rx3, Duration::from_secs(90));
    eprintln!("Turn 3 resumed ({o3:?}): {r3:?}");
    assert_eq!(o3, TurnOutcome::Completed);
    assert!(r3.contains("NEBULA-7429"), "expected post-restart resumed recall, got: {r3:?}");

    client2.shutdown();
    let _ = std::fs::remove_dir_all(dir);
}
