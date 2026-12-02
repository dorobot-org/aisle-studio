//! Pure-Rust stdio transport adapters for Codex, Claude Code, and Octos (ADR 0003 D3).

pub mod claude;
pub mod codex;
pub mod octos;

use crate::security::apply_sanitized_env;
use crate::types::{ProviderProbe, RuntimeKind};
use std::path::PathBuf;
use std::process::Command;

/// Non-blocking CLI probe inspecting installed local binaries without touching user credentials.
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
    }
}

pub fn probe_all_runtimes() -> Vec<ProviderProbe> {
    RuntimeKind::ALL.into_iter().map(probe_runtime).collect()
}

pub fn which_binary(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn read_binary_version(path: &std::path::Path) -> Option<String> {
    let mut cmd = Command::new(path);
    cmd.arg("--version");
    apply_sanitized_env(&mut cmd, None);
    let output = cmd.output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first = stdout.lines().next()?.trim();
    if first.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let alt = stderr.lines().next()?.trim();
        (!alt.is_empty()).then(|| alt.to_owned())
    } else {
        Some(first.to_owned())
    }
}
