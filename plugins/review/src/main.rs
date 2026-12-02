use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum ReviewStatus {
    #[default]
    Open,
    AiWorking,
    Lgtm,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReviewMessage {
    author: String,
    body: String,
    timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReviewThread {
    id: String,
    file: String,
    line: Option<usize>,
    side: String,
    resolved: bool,
    submitted: bool,
    messages: Vec<ReviewMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ReviewState {
    repo_root: String,
    status: ReviewStatus,
    threads: Vec<ReviewThread>,
    #[serde(default)]
    last_error: Option<String>,
}

fn now_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

fn run_reply_cli(args: &[String]) -> Result<(), String> {
    let mut file: Option<PathBuf> = None;
    let mut thread_id: Option<String> = None;
    let mut body: Option<String> = None;
    let mut resolve = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--file" => {
                i += 1;
                file = args.get(i).map(PathBuf::from);
            }
            "--thread" => {
                i += 1;
                thread_id = args.get(i).cloned();
            }
            "--body" => {
                i += 1;
                body = args.get(i).cloned();
            }
            "--resolve" => {
                resolve = true;
            }
            other => return Err(format!("unknown flag: {other}")),
        }
        i += 1;
    }

    let file = file.ok_or("--file is required")?;
    let thread_id = thread_id.ok_or("--thread is required")?;
    let body = body.ok_or("--body is required")?;

    let raw = fs::read_to_string(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
    let mut state: ReviewState =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", file.display()))?;

    let thread = state
        .threads
        .iter_mut()
        .find(|t| t.id == thread_id)
        .ok_or_else(|| format!("thread '{thread_id}' not found"))?;
    thread.messages.push(ReviewMessage {
        author: "ai".to_string(),
        body,
        timestamp: now_timestamp(),
    });
    if resolve {
        thread.resolved = true;
    }
    state.status = ReviewStatus::Open;
    state.last_error = None;

    let json = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
    let tmp = file.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &file).map_err(|e| format!("rename {}: {e}", file.display()))?;
    println!("replied to thread {thread_id}");
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("reply") {
        if let Err(err) = run_reply_cli(&args[2..]) {
            eprintln!("conductty-plugin-review reply error: {err}");
            std::process::exit(1);
        }
        return;
    }

    // Standard plugin fallback if invoked via stdin JSON
    let mut raw = String::new();
    let _ = std::io::stdin().take(64 * 1024).read_to_string(&mut raw);
    println!(
        "{{\"title\":\"Code Review\",\"sections\":[],\"effects\":[],\"error\":null}}"
    );
}
