use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize)]
struct PluginRequest {
    method: String,
    #[serde(default)]
    action_id: Option<String>,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    config: Value,
}

#[derive(Debug, Clone, Deserialize)]
struct ConducttySession {
    pane_id: u64,
    #[serde(default)]
    ws_name: String,
    #[serde(default)]
    tab_idx: usize,
    #[serde(default)]
    tab_name: Option<String>,
    #[serde(default)]
    pane_name: Option<String>,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    is_focused: bool,
}

#[derive(Debug, Deserialize)]
struct ClaudeHistoryRow {
    #[serde(default, rename = "sessionId")]
    session_id: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    display: String,
    #[serde(default)]
    timestamp: i64,
}

#[derive(Debug, Deserialize)]
struct CodexIndexRow {
    #[serde(default)]
    id: String,
    #[serde(default)]
    thread_name: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Serialize)]
struct DrawerCustomAction {
    id: String,
    label: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum DrawerEffect {
    FocusPane { pane_id: u64 },
    SendToPane { text: String },
}

#[derive(Debug, Serialize)]
struct DrawerItem {
    id: String,
    title: String,
    subtitle: String,
    badge: Option<String>,
    actions: Vec<DrawerCustomAction>,
}

#[derive(Debug, Serialize)]
struct DrawerSection {
    id: String,
    title: String,
    items: Vec<DrawerItem>,
}

#[derive(Debug, Serialize)]
struct DrawerPluginView {
    title: String,
    sections: Vec<DrawerSection>,
    effects: Vec<DrawerEffect>,
    error: Option<String>,
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn status_rank(status: &str) -> u8 {
    match status {
        "ASK" => 0,
        "RUN" => 1,
        "WAIT" => 2,
        "DONE" => 3,
        _ => 4,
    }
}

fn is_target_agent(agent: &str, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return matches!(agent, "Claude Code" | "Antigravity" | "Codex");
    }
    allowed
        .iter()
        .any(|a| a.eq_ignore_ascii_case(agent.trim()))
}

fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let escaped = s.replace('\'', "'\\''");
    format!("'{escaped}'")
}

fn truncate_one_line(s: &str, max_chars: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in one.chars().enumerate() {
        if i >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn tail_lines(path: &PathBuf, max_bytes: u64) -> Vec<String> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    let len = meta.len();
    let start = len.saturating_sub(max_bytes);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut reader = BufReader::new(file);
    let mut lines = Vec::new();
    let mut first = start > 0;
    let mut buf = String::new();
    while reader.read_line(&mut buf).unwrap_or(0) > 0 {
        if first {
            first = false;
            buf.clear();
            continue;
        }
        let trimmed = buf.trim().to_string();
        if !trimmed.is_empty() {
            lines.push(trimmed);
        }
        buf.clear();
    }
    lines
}

fn load_past_sessions(limit: usize, allowed: &[String]) -> Vec<(DrawerItem, String)> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let mut items: Vec<(i64, DrawerItem, String)> = Vec::new();

    if is_target_agent("Claude Code", allowed) {
        let hist_path = home.join(".claude").join("history.jsonl");
        let mut by_id: HashMap<String, (i64, String, String)> = HashMap::new();
        for line in tail_lines(&hist_path, 512 * 1024) {
            let Ok(row) = serde_json::from_str::<ClaudeHistoryRow>(&line) else {
                continue;
            };
            if row.session_id.is_empty() {
                continue;
            }
            let entry = by_id
                .entry(row.session_id)
                .or_insert_with(|| (row.timestamp, row.project.clone(), String::new()));
            if row.timestamp >= entry.0 {
                entry.0 = row.timestamp;
                if !row.project.is_empty() {
                    entry.1 = row.project;
                }
            }
            let disp = row.display.trim();
            if !disp.is_empty() && !disp.starts_with('/') {
                entry.2 = disp.to_string();
            }
        }
        for (sid, (ts, project, display)) in by_id {
            let proj_name = std::path::Path::new(&project)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&project);
            let title = if proj_name.is_empty() {
                format!("Claude Code  ·  {}", &sid[..sid.len().min(8)])
            } else {
                format!("Claude Code  ·  {proj_name}")
            };
            let subtitle = if display.is_empty() {
                project.clone()
            } else {
                truncate_one_line(&display, 72)
            };
            let cmd = if project.is_empty() {
                format!("claude --resume {}\n", shell_quote(&sid))
            } else {
                format!(
                    "cd {} && claude --resume {}\n",
                    shell_quote(&project),
                    shell_quote(&sid)
                )
            };
            let id = format!("resume:claude:{sid}");
            items.push((
                ts,
                DrawerItem {
                    id: id.clone(),
                    title,
                    subtitle,
                    badge: Some("PAST".to_string()),
                    actions: vec![DrawerCustomAction {
                        id: "resume_session".to_string(),
                        label: "Resume".to_string(),
                    }],
                },
                cmd,
            ));
        }
    }

    if is_target_agent("Codex", allowed) {
        let idx_path = home.join(".codex").join("session_index.jsonl");
        let mut codex_rows: Vec<(usize, CodexIndexRow)> = Vec::new();
        for (seq, line) in tail_lines(&idx_path, 256 * 1024).into_iter().enumerate() {
            if let Ok(row) = serde_json::from_str::<CodexIndexRow>(&line)
                && !row.id.is_empty()
            {
                codex_rows.push((seq, row));
            }
        }
        for (seq, row) in codex_rows {
            let title = format!("Codex  ·  {}", truncate_one_line(&row.thread_name, 48));
            let subtitle = if row.updated_at.is_empty() {
                row.id.clone()
            } else {
                row.updated_at.clone()
            };
            let cmd = format!("codex resume {}\n", shell_quote(&row.id));
            let id = format!("resume:codex:{}", row.id);
            items.push((
                seq as i64,
                DrawerItem {
                    id,
                    title,
                    subtitle,
                    badge: Some("PAST".to_string()),
                    actions: vec![DrawerCustomAction {
                        id: "resume_session".to_string(),
                        label: "Resume".to_string(),
                    }],
                },
                cmd,
            ));
        }
    }

    items.sort_by_key(|a| std::cmp::Reverse(a.0));
    items.truncate(limit);
    items.into_iter().map(|(_, item, cmd)| (item, cmd)).collect()
}

fn build_view(config: &Value) -> (DrawerPluginView, HashMap<String, String>) {
    let allowed_agents: Vec<String> = config
        .get("agents")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mut sessions: Vec<ConducttySession> = config
        .get("_conductty_sessions")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();

    sessions.retain(|s| is_target_agent(&s.agent, &allowed_agents));
    sessions.sort_by_key(|s| (status_rank(&s.status), s.agent.clone(), s.pane_id));

    let active_items: Vec<DrawerItem> = sessions
        .into_iter()
        .map(|s| {
            let tab_label = s
                .tab_name
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format!("Tab {}", s.tab_idx + 1));
            let pane_label = s
                .pane_name
                .filter(|p| !p.trim().is_empty())
                .unwrap_or_else(|| format!("Pane {}", s.pane_id));
            let current_tag = if s.is_focused { " (current)" } else { "" };
            let title = format!(
                "{}  ·  {} / {} / {}{}",
                s.agent, s.ws_name, tab_label, pane_label, current_tag
            );
            let subtitle = if s.summary.trim().is_empty() {
                format!("Pane {}", s.pane_id)
            } else {
                s.summary.trim().to_string()
            };
            DrawerItem {
                id: format!("pane:{}", s.pane_id),
                title,
                subtitle,
                badge: if s.status.is_empty() {
                    None
                } else {
                    Some(s.status)
                },
                actions: vec![DrawerCustomAction {
                    id: "focus_pane".to_string(),
                    label: "Jump".to_string(),
                }],
            }
        })
        .collect();

    let past_limit = config
        .get("past_limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(25) as usize;
    let past_pairs = load_past_sessions(past_limit, &allowed_agents);
    let mut resume_cmds = HashMap::new();
    let mut past_items = Vec::with_capacity(past_pairs.len());
    for (item, cmd) in past_pairs {
        resume_cmds.insert(item.id.clone(), cmd);
        past_items.push(item);
    }

    let mut sections = Vec::new();
    if !active_items.is_empty() {
        sections.push(DrawerSection {
            id: "active_sessions".to_string(),
            title: "Active Sessions (Conductty)".to_string(),
            items: active_items,
        });
    }
    if !past_items.is_empty() {
        sections.push(DrawerSection {
            id: "past_sessions".to_string(),
            title: "Past Sessions (Resume in Pane)".to_string(),
            items: past_items,
        });
    }

    (
        DrawerPluginView {
            title: "AI Sessions".to_string(),
            sections,
            effects: Vec::new(),
            error: None,
        },
        resume_cmds,
    )
}

fn main() {
    let mut raw = String::new();
    if std::io::stdin().take(256 * 1024).read_to_string(&mut raw).is_err() {
        return;
    }
    let req: PluginRequest = match serde_json::from_str(&raw) {
        Ok(r) => r,
        Err(e) => {
            let view = DrawerPluginView {
                title: "AI Sessions".to_string(),
                sections: Vec::new(),
                effects: Vec::new(),
                error: Some(format!("invalid request: {e}")),
            };
            println!("{}", serde_json::to_string(&view).unwrap_or_default());
            return;
        }
    };

    let (mut view, resume_cmds) = build_view(&req.config);
    if req.method == "action" {
        match req.action_id.as_deref() {
            Some("focus_pane") => {
                if let Some(pane_id) = req
                    .item_id
                    .as_deref()
                    .and_then(|id| id.strip_prefix("pane:"))
                    .and_then(|num| num.parse::<u64>().ok())
                {
                    view.effects.push(DrawerEffect::FocusPane { pane_id });
                }
            }
            Some("resume_session") => {
                if let Some(id) = req.item_id.as_deref()
                    && let Some(cmd) = resume_cmds.get(id)
                {
                    view.effects
                        .push(DrawerEffect::SendToPane { text: cmd.clone() });
                }
            }
            _ => {}
        }
    }

    println!("{}", serde_json::to_string(&view).unwrap_or_default());
}
