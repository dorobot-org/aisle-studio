//! Pure-Rust native stdio transport adapters for Codex, Antigravity, Claude Code, and Octos.

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod octos;

pub use crate::runtime_path::which_binary;
use crate::security::apply_sanitized_env;
use crate::types::{
    AgentError, BridgeEvent, LocalAgentProfile, ProviderProbe, RuntimeKind,
};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

/// Lets the owner of an agent turn end it (Stop All, a new prompt, a change of safety policy).
/// The runtime process is killed within a moment and the turn returns `AgentError::Cancelled`.
#[derive(Clone, Debug, Default)]
pub struct TurnStop(Arc<AtomicBool>);

impl TurnStop {
    pub fn stop(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_stopped(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Hands one event of a turn to its listener. A turn nobody listens to any more has been
/// abandoned by its owner: it ends, so that no runtime goes on acting unseen and unlogged.
fn forward_turn_event<F: Fn()>(
    tx: &mpsc::Sender<BridgeEvent>,
    ev: BridgeEvent,
    on_signal: &F,
) -> Result<(), AgentError> {
    tx.send(ev)
        .map_err(|_| AgentError::Cancelled { outcome_unknown: true })?;
    on_signal();
    Ok(())
}

/// Fast non-blocking CLI presence probe (`--version` + Octos profiles) without claiming auth readiness.
pub fn probe_runtime(kind: RuntimeKind) -> ProviderProbe {
    let bin = kind.default_binary();
    let path = which_binary(bin);
    let version = path.as_deref().and_then(read_binary_version);
    let discovered_profiles = if kind == RuntimeKind::Octos {
        octos::discover_local_profiles()
    } else {
        Vec::new()
    };
    ProviderProbe {
        runtime: kind,
        installed: path.is_some(),
        binary_path: path.map(|p| p.to_string_lossy().into_owned()),
        version,
        discovered_profiles,
        auth_verified: false,
        account_label: None,
        auth_detail: None,
        live_models: Vec::new(),
    }
}

pub fn probe_all_runtimes() -> Vec<ProviderProbe> {
    RuntimeKind::ALL.into_iter().map(probe_runtime).collect()
}

/// Runs real Hagency-style native account & model qualification without touching raw secrets.
pub fn qualify_runtime(kind: RuntimeKind, cwd: &Path) -> ProviderProbe {
    let mut probe = probe_runtime(kind);
    let Some(bin_str) = probe.binary_path.clone() else {
        probe.auth_detail = Some(format!(
            "`{}` CLI not found locally. Install it, then click Check local account.",
            kind.default_binary()
        ));
        return probe;
    };
    let bin = PathBuf::from(bin_str);
    match kind {
        RuntimeKind::Codex => match codex::qualify_codex_native(&bin, cwd) {
            Ok((verified, label, detail, models)) => {
                probe.auth_verified = verified;
                probe.account_label = label;
                probe.auth_detail = detail;
                probe.live_models = models;
            }
            Err(err) => {
                probe.auth_verified = false;
                probe.auth_detail = Some(format!("Codex native handshake failed: {err}"));
            }
        },
        RuntimeKind::Antigravity => match antigravity::qualify_agy_native(&bin, cwd) {
            Ok((verified, label, detail, models)) => {
                probe.auth_verified = verified;
                probe.account_label = label;
                probe.auth_detail = detail;
                probe.live_models = models;
            }
            Err(err) => {
                probe.auth_verified = false;
                probe.auth_detail = Some(format!("Antigravity ACP handshake failed: {err}"));
            }
        },
        RuntimeKind::ClaudeCode => {
            let mut cmd = Command::new(&bin);
            cmd.args(["auth", "status"]).current_dir(cwd);
            apply_sanitized_env(&mut cmd, None);
            if let Ok(out) = cmd.output() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout.trim()) {
                    let logged_in = val
                        .get("loggedIn")
                        .or_else(|| val.get("logged_in"))
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    if out.status.success() && logged_in {
                        probe.auth_verified = true;
                        let email = val.get("email").and_then(serde_json::Value::as_str);
                        let sub = val
                            .get("subscriptionType")
                            .or_else(|| val.get("authMethod"))
                            .and_then(serde_json::Value::as_str);
                        probe.account_label = Some(match (email, sub) {
                            (Some(e), Some(s)) if !e.is_empty() && !s.is_empty() => {
                                format!("{e} ({s})")
                            }
                            (Some(e), _) if !e.is_empty() => e.to_owned(),
                            (_, Some(s)) if !s.is_empty() => format!("Claude · {s}"),
                            _ => "Claude account".into(),
                        });
                        probe.auth_detail = Some("Verified via native `claude auth status`".into());
                    } else {
                        probe.auth_verified = false;
                        probe.auth_detail = Some(
                            "Claude Code is installed but not signed in — click Sign in on provider's page."
                                .into(),
                        );
                    }
                } else {
                    let text = format!("{stdout}\n{stderr}");
                    let lower = text.to_lowercase();
                    if out.status.success() && lower.lines().map(str::trim).any(|line|
                        line == "logged in" || line.starts_with("logged in as ") || line == "authenticated")
                    {
                        probe.auth_verified = true;
                        probe.account_label = Some("Claude account".into());
                        probe.auth_detail = Some("Verified via native `claude auth status`".into());
                    } else {
                        probe.auth_verified = false;
                        probe.auth_detail = Some(
                            "Claude Code is installed but not signed in — click Sign in on provider's page."
                                .into(),
                        );
                    }
                }
            } else {
                probe.auth_detail = Some("Unable to run `claude auth status`.".into());
            }
        }
        RuntimeKind::Octos => {
            match octos::profiles_with_credentials(&bin, cwd, &probe.discovered_profiles) {
                Ok(ready) if !ready.is_empty() => {
                    probe.auth_verified = true;
                    probe.account_label = Some(format!("{} configured Octos profile(s)", ready.len()));
                    probe.auth_detail = Some("Using provider credentials from your local Octos profile.".into());
                    probe.live_models = ready.into_iter().map(|id| (id.clone(), id)).collect();
                }
                Ok(_) => probe.auth_detail = Some("No enabled Octos profile with available provider credentials.".into()),
                Err(_) => probe.auth_detail = Some("Could not check the local Octos provider credentials.".into()),
            }
        }
    }
    probe
}

/// Launches the provider's native sign-in flow (browser OAuth) without storing credentials in Studio.
pub fn start_provider_login(kind: RuntimeKind, cwd: &Path) -> Result<String, AgentError> {
    let bin = which_binary(kind.default_binary()).ok_or_else(|| {
        AgentError::ProcessFailed(format!("`{}` CLI not found locally", kind.default_binary()))
    })?;
    match kind {
        RuntimeKind::Codex => {
            // Try native `codex login` (opens browser OAuth cleanly in Codex's own keyring/store).
            let mut cmd = Command::new(&bin);
            cmd.arg("login")
                .current_dir(cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            apply_sanitized_env(&mut cmd, None);
            cmd.spawn()
                .map_err(|e| AgentError::ProcessFailed(format!("launch `codex login`: {e}")))?;
            Ok("Opened Codex sign-in in your browser. Finish login there, then click Check local account.".into())
        }
        RuntimeKind::Antigravity => {
            let mut cmd = Command::new(&bin);
            cmd.arg("login")
                .current_dir(cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            apply_sanitized_env(&mut cmd, None);
            cmd.spawn()
                .map_err(|e| AgentError::ProcessFailed(format!("launch `agy login`: {e}")))?;
            Ok("Opened Antigravity sign-in in your browser. Finish login there, then click Check local account.".into())
        }
        RuntimeKind::ClaudeCode => {
            let mut cmd = Command::new(&bin);
            cmd.args(["auth", "login"])
                .current_dir(cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            apply_sanitized_env(&mut cmd, None);
            cmd.spawn()
                .map_err(|e| AgentError::ProcessFailed(format!("launch `claude auth login`: {e}")))?;
            Ok("Opened Claude Code sign-in in your browser. Finish login there, then click Check local account.".into())
        }
        RuntimeKind::Octos => Ok(
            "Configure Octos locally with `octos init` in your terminal, then click Check local account."
                .into(),
        ),
    }
}

/// Executes one live turn over the connected native stdio bridge (`codex app-server`,
/// `claude -p --output-format stream-json`, or `octos serve --stdio`) WITHOUT MCP,
/// streaming `BridgeEvent`s to `tx` and returning the accumulated assistant reply text.
pub fn run_native_turn<F>(
    profile: &LocalAgentProfile,
    prompt: &str,
    cwd: &Path,
    turn_id: &str,
    tx: &mpsc::Sender<BridgeEvent>,
    on_signal: F,
) -> Result<String, AgentError>
where
    F: Fn(),
{
    let bin = which_binary(profile.runtime.default_binary()).ok_or_else(|| {
        AgentError::ProcessFailed(format!(
            "`{}` CLI not found locally",
            profile.runtime.default_binary()
        ))
    })?;
    run_native_turn_with_binary(bin, profile, prompt, cwd, turn_id, tx, on_signal, &TurnStop::default())
}

/// [`run_native_turn`] for a turn its owner may have to end: see [`TurnStop`].
pub fn run_native_turn_stoppable<F>(
    profile: &LocalAgentProfile,
    prompt: &str,
    cwd: &Path,
    turn_id: &str,
    tx: &mpsc::Sender<BridgeEvent>,
    on_signal: F,
    stop: &TurnStop,
) -> Result<String, AgentError>
where
    F: Fn(),
{
    let bin = which_binary(profile.runtime.default_binary()).ok_or_else(|| {
        AgentError::ProcessFailed(format!(
            "`{}` CLI not found locally",
            profile.runtime.default_binary()
        ))
    })?;
    run_native_turn_with_binary(bin, profile, prompt, cwd, turn_id, tx, on_signal, stop)
}

/// [`run_native_turn`] with the runtime executable given by the caller (the CLI found on PATH
/// in the app, a stand-in in tests) and the switch that ends the turn.
#[allow(clippy::too_many_arguments)]
pub fn run_native_turn_with_binary<F>(
    bin: PathBuf,
    profile: &LocalAgentProfile,
    prompt: &str,
    cwd: &Path,
    turn_id: &str,
    tx: &mpsc::Sender<BridgeEvent>,
    on_signal: F,
    stop: &TurnStop,
) -> Result<String, AgentError>
where
    F: Fn(),
{
    let mut spec = crate::harness::AgentRunSpec::from_profile(
        profile,
        cwd.to_path_buf(),
        turn_id,
        prompt,
    );
    spec.binary_override = Some(bin);
    let res = crate::harness::run_prompt_streaming(
        &spec,
        |ev| forward_turn_event(tx, ev, &on_signal),
        stop,
    )?;
    Ok(res.reply)
}

fn read_binary_version(path: &std::path::Path) -> Option<String> {
    let mut cmd = Command::new(path);
    cmd.arg("--version");
    apply_sanitized_env(&mut cmd, None);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}
