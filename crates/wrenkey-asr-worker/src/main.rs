use std::io::{self, BufRead, Write};

use wrenkey_core::{ASRWorkerCommand, ASRWorkerEventEnvelope};

/// Ephemeral ASR child worker entrypoint (full implementation owned by `worker-platform-builder`).
fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(cmd) = serde_json::from_str::<ASRWorkerCommand>(trimmed) else {
            continue;
        };
        if cmd.cmd == "shutdown" {
            let bye = ASRWorkerEventEnvelope {
                event: "bye".to_string(),
                id: None,
                committed: None,
                volatile: None,
                text: None,
                latency_ms: None,
                load_ms: None,
                pid: Some(std::process::id()),
                backend: Some("stub".to_string()),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
                message: None,
            };
            if let Ok(json) = serde_json::to_string(&bye) {
                let _ = writeln!(stdout, "{json}");
                let _ = stdout.flush();
            }
            break;
        }
    }
}
