use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::Stdio;

use chrono::{DateTime, Local, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

#[derive(Debug, Deserialize)]
#[serde(default)]
struct PluginRequest {
    protocol_version: u32,
    method: String,
    config: CalendarPluginConfig,
}

impl Default for PluginRequest {
    fn default() -> Self {
        Self {
            protocol_version: 1,
            method: "fetch".to_string(),
            config: CalendarPluginConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct CalendarPluginConfig {
    /// "macos_calendar" | "google_calendar"
    source: String,
    /// macos_calendar: filter by calendar names (empty = all)
    calendars: Vec<String>,
    /// google_calendar: calendar IDs (default: ["primary"])
    calendar_ids: Vec<String>,
    /// google_calendar: OAuth2 token JSON path
    token_path: String,
    /// google_calendar: OAuth2 client credentials JSON path (optional)
    credentials_path: String,
    show_past: bool,
    limit: usize,
}

impl Default for CalendarPluginConfig {
    fn default() -> Self {
        Self {
            source: "macos_calendar".to_string(),
            calendars: Vec::new(),
            calendar_ids: vec!["primary".to_string()],
            token_path: "~/.config/conductty/google-calendar-token.json".to_string(),
            credentials_path: "~/.config/conductty/google-calendar-credentials.json".to_string(),
            show_past: false,
            limit: 30,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct DrawerItem {
    id: String,
    title: String,
    subtitle: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    badge: Option<String>,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    send_text: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct DrawerSection {
    id: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    accent: Option<String>,
    #[serde(default)]
    items: Vec<DrawerItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct DrawerPluginView {
    title: String,
    sections: Vec<DrawerSection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct CalendarEvent {
    id: String,
    title: String,
    start: Option<DateTime<Local>>,
    end: Option<DateTime<Local>>,
    all_day: bool,
    calendar_name: String,
    location: String,
    description: String,
    meeting_url: String,
}

fn expand_tilde(path: &str) -> PathBuf {
    let trimmed = path.trim();
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

fn extract_meeting_url(texts: &[&str]) -> String {
    for text in texts {
        for token in text.split_whitespace() {
            let trimmed = token.trim_matches(|c: char| matches!(c, '<' | '>' | '"' | '\'' | '(' | ')' | ','));
            if (trimmed.starts_with("https://meet.google.com/")
                || trimmed.starts_with("https://zoom.us/")
                || trimmed.contains(".zoom.us/j/")
                || trimmed.starts_with("https://teams.microsoft.com/"))
                && !trimmed.is_empty()
            {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn today_bounds() -> (DateTime<Local>, DateTime<Local>) {
    let now = Local::now();
    let date: NaiveDate = now.date_naive();
    let start = Local
        .from_local_datetime(&date.and_hms_opt(0, 0, 0).expect("valid midnight"))
        .single()
        .unwrap_or(now);
    let end = start + chrono::Duration::days(1);
    (start, end)
}

#[derive(Debug, Deserialize)]
struct JxaEvent {
    id: String,
    title: String,
    start_ms: i64,
    end_ms: i64,
    all_day: bool,
    calendar: String,
    location: String,
    description: String,
    url: String,
}

const EVENTKIT_SWIFT_SRC: &str = r#"
import EventKit
import Foundation

struct OutEvent: Codable {
    let id: String
    let title: String
    let start_ms: Int64
    let end_ms: Int64
    let all_day: Bool
    let calendar: String
    let location: String
    let description: String
    let url: String
}

let status = EKEventStore.authorizationStatus(for: .event)
let store = EKEventStore()
var granted = (status == .fullAccess || status == .authorized)

if status == .notDetermined {
    let sem = DispatchSemaphore(value: 0)
    store.requestFullAccessToEvents { ok, err in
        granted = ok
        if let err = err {
            fputs("EventKit error: \(err.localizedDescription)\n", stderr)
        }
        sem.signal()
    }
    if sem.wait(timeout: .now() + 8) == .timedOut {
        fputs("Calendar permission prompt timed out; please allow access in System Settings > Privacy & Security > Calendars\n", stderr)
        exit(1)
    }
}

if !granted {
    fputs("Calendar access denied (enable in System Settings > Privacy & Security > Calendars)\n", stderr)
    exit(1)
}

let cal = Calendar.current
let start = cal.startOfDay(for: Date())
let end = cal.date(byAdding: .day, value: 1, to: start)!
let pred = store.predicateForEvents(withStart: start, end: end, calendars: nil)
let events = store.events(matching: pred)

let out: [OutEvent] = events.map { ev in
    OutEvent(
        id: ev.eventIdentifier ?? UUID().uuidString,
        title: ev.title ?? "(No title)",
        start_ms: Int64((ev.startDate?.timeIntervalSince1970 ?? 0) * 1000.0),
        end_ms: Int64((ev.endDate?.timeIntervalSince1970 ?? 0) * 1000.0),
        all_day: ev.isAllDay,
        calendar: ev.calendar?.title ?? "",
        location: ev.location ?? "",
        description: ev.notes ?? "",
        url: ev.url?.absoluteString ?? ""
    )
}

let encoder = JSONEncoder()
if let data = try? encoder.encode(out), let str = String(data: data, encoding: .utf8) {
    print(str)
} else {
    print("[]")
}
"#;

async fn ensure_eventkit_helper() -> Result<PathBuf, String> {
    let home = std::env::var("HOME").map_err(|_| "HOME not set".to_string())?;
    let cache_dir = PathBuf::from(home).join(".cache").join("conductty");
    fs::create_dir_all(&cache_dir).map_err(|e| format!("failed to create cache dir: {e}"))?;
    let bin_path = cache_dir.join("calendar-eventkit-helper-v1");
    if bin_path.exists() {
        return Ok(bin_path);
    }
    let src_path = cache_dir.join("calendar-eventkit-helper-v1.swift");
    fs::write(&src_path, EVENTKIT_SWIFT_SRC)
        .map_err(|e| format!("failed to write swift helper: {e}"))?;
    let output = Command::new("swiftc")
        .args([
            src_path.to_string_lossy().as_ref(),
            "-O",
            "-o",
            bin_path.to_string_lossy().as_ref(),
        ])
        .output()
        .await
        .map_err(|e| format!("failed to run swiftc: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "swiftc failed".to_string()
        } else {
            stderr
        });
    }
    Ok(bin_path)
}

async fn fetch_macos_calendar_events(cfg: &CalendarPluginConfig) -> Result<Vec<CalendarEvent>, String> {
    if !cfg!(target_os = "macos") {
        return Err("source = \"macos_calendar\" is only supported on macOS".to_string());
    }
    let helper = ensure_eventkit_helper().await?;
    let output = Command::new(&helper)
        .output()
        .await
        .map_err(|e| format!("failed to run EventKit helper: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "EventKit helper failed".to_string()
        } else {
            stderr
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let raw: Vec<JxaEvent> = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("failed to parse Calendar output: {e}"))?;

    Ok(raw
        .into_iter()
        .filter(|ev| cfg.calendars.is_empty() || cfg.calendars.iter().any(|c| c == &ev.calendar))
        .map(|ev| {
            let start = DateTime::from_timestamp_millis(ev.start_ms).map(|dt| dt.with_timezone(&Local));
            let end = DateTime::from_timestamp_millis(ev.end_ms).map(|dt| dt.with_timezone(&Local));
            let meeting_url = if !ev.url.trim().is_empty() {
                ev.url.trim().to_string()
            } else {
                extract_meeting_url(&[&ev.location, &ev.description])
            };
            CalendarEvent {
                id: ev.id,
                title: ev.title,
                start,
                end,
                all_day: ev.all_day,
                calendar_name: ev.calendar,
                location: ev.location,
                description: ev.description,
                meeting_url,
            }
        })
        .collect())
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct GoogleTokenFile {
    access_token: String,
    refresh_token: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    expires_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct GoogleEventsResponse {
    #[serde(default)]
    items: Vec<GoogleEventItem>,
    error: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct GoogleEventItem {
    id: Option<String>,
    summary: Option<String>,
    location: Option<String>,
    description: Option<String>,
    #[serde(rename = "hangoutLink")]
    hangout_link: Option<String>,
    #[serde(rename = "htmlLink")]
    html_link: Option<String>,
    start: Option<GoogleEventTime>,
    end: Option<GoogleEventTime>,
}

#[derive(Debug, Deserialize)]
struct GoogleEventTime {
    #[serde(rename = "dateTime")]
    date_time: Option<String>,
    date: Option<String>,
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn refresh_google_token_if_needed(
    cfg: &CalendarPluginConfig,
    token: &mut GoogleTokenFile,
) -> Result<(), String> {
    let now = Local::now().timestamp();
    if let Some(exp) = token.expires_at
        && exp > now + 60
        && !token.access_token.is_empty()
    {
        return Ok(());
    }
    let Some(refresh_token) = token.refresh_token.clone() else {
        return if token.access_token.is_empty() {
            Err("google token missing access_token and refresh_token".to_string())
        } else {
            Ok(())
        };
    };
    let (client_id, client_secret) = match (&token.client_id, &token.client_secret) {
        (Some(id), Some(sec)) => (id.clone(), sec.clone()),
        _ => {
            let cred_path = expand_tilde(&cfg.credentials_path);
            let raw = fs::read_to_string(&cred_path)
                .map_err(|e| format!("failed to read credentials {}: {e}", cred_path.display()))?;
            let v: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|e| format!("invalid credentials json: {e}"))?;
            let block = v.get("installed").or_else(|| v.get("web")).unwrap_or(&v);
            let id = block
                .get("client_id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let sec = block
                .get("client_secret")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if id.is_empty() || sec.is_empty() {
                return Err("missing client_id/client_secret in credentials".to_string());
            }
            (id, sec)
        }
    };

    use tokio::io::AsyncWriteExt;
    let body_form = format!(
        "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
        percent_encode(&client_id),
        percent_encode(&client_secret),
        percent_encode(&refresh_token),
    );
    let mut child = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "10",
            "-X",
            "POST",
            "https://oauth2.googleapis.com/token",
            "-d",
            "@-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl token refresh failed: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(body_form.as_bytes()).await;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|e| format!("curl token refresh failed: {e}"))?;

    let body: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("invalid token refresh response: {e}"))?;
    let Some(new_access) = body.get("access_token").and_then(|x| x.as_str()) else {
        return Err(format!("token refresh failed: {body}"));
    };
    token.access_token = new_access.to_string();
    if let Some(expires_in) = body.get("expires_in").and_then(|x| x.as_i64()) {
        token.expires_at = Some(now + expires_in);
    }
    let token_path = expand_tilde(&cfg.token_path);
    if let Ok(json) = serde_json::to_string_pretty(token) {
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            if let Ok(mut f) = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&token_path)
            {
                let _ = f.write_all(json.as_bytes());
            }
        }
        #[cfg(not(unix))]
        {
            let _ = fs::write(token_path, json);
        }
    }
    Ok(())
}

async fn fetch_google_calendar_events(
    cfg: &CalendarPluginConfig,
) -> Result<Vec<CalendarEvent>, String> {
    let token_path = expand_tilde(&cfg.token_path);
    let token_raw = fs::read_to_string(&token_path).map_err(|e| {
        format!(
            "failed to read Google Calendar token at {}: {e}",
            token_path.display()
        )
    })?;
    let mut token: GoogleTokenFile = serde_json::from_str(&token_raw)
        .map_err(|e| format!("invalid Google Calendar token JSON: {e}"))?;
    refresh_google_token_if_needed(cfg, &mut token).await?;

    let (day_start, day_end) = today_bounds();
    let time_min = day_start.to_rfc3339();
    let time_max = day_end.to_rfc3339();
    let cal_ids = if cfg.calendar_ids.is_empty() {
        vec!["primary".to_string()]
    } else {
        cfg.calendar_ids.clone()
    };

    let mut all_events = Vec::new();
    let encoded_min = percent_encode(&time_min);
    let encoded_max = percent_encode(&time_max);
    for cal_id in cal_ids {
        let encoded_cal = percent_encode(&cal_id);
        let url = format!(
            "https://www.googleapis.com/calendar/v3/calendars/{encoded_cal}/events?singleEvents=true&orderBy=startTime&timeMin={encoded_min}&timeMax={encoded_max}"
        );
        use tokio::io::AsyncWriteExt;
        let mut child = Command::new("curl")
            .args(["-sS", "--max-time", "10", "-K", "-", &url])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("curl failed: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let safe_tok = token.access_token.replace(['\r', '\n', '"'], "");
            let cfg_line = format!("header = \"Authorization: Bearer {safe_tok}\"\n");
            let _ = stdin.write_all(cfg_line.as_bytes()).await;
        }
        let output = child
            .wait_with_output()
            .await
            .map_err(|e| format!("curl failed: {e}"))?;

        let resp: GoogleEventsResponse = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("failed to parse Google Calendar response: {e}"))?;
        if let Some(err) = resp.error {
            return Err(format!("Google Calendar API error: {err}"));
        }

        for item in resp.items {
            let all_day = item
                .start
                .as_ref()
                .is_some_and(|s| s.date.is_some() && s.date_time.is_none());
            let start = item
                .start
                .as_ref()
                .and_then(|s| s.date_time.as_deref())
                .and_then(|dt| DateTime::parse_from_rfc3339(dt).ok())
                .map(|dt| dt.with_timezone(&Local));
            let end = item
                .end
                .as_ref()
                .and_then(|e| e.date_time.as_deref())
                .and_then(|dt| DateTime::parse_from_rfc3339(dt).ok())
                .map(|dt| dt.with_timezone(&Local));
            let loc = item.location.unwrap_or_default();
            let desc = item.description.unwrap_or_default();
            let meeting_url = item
                .hangout_link
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| {
                    let extracted = extract_meeting_url(&[&loc, &desc]);
                    if extracted.is_empty() {
                        item.html_link.unwrap_or_default()
                    } else {
                        extracted
                    }
                });

            all_events.push(CalendarEvent {
                id: item.id.unwrap_or_default(),
                title: item.summary.unwrap_or_else(|| "(No title)".to_string()),
                start,
                end,
                all_day,
                calendar_name: cal_id.clone(),
                location: loc,
                description: desc,
                meeting_url,
            });
        }
    }
    Ok(all_events)
}

fn build_calendar_view(mut events: Vec<CalendarEvent>, cfg: &CalendarPluginConfig) -> DrawerPluginView {
    let now = Local::now();
    events.sort_by_key(|e| (e.all_day, e.start.map(|d| d.timestamp()).unwrap_or(0)));

    let mut now_next = Vec::new();
    let mut today = Vec::new();
    let mut all_day = Vec::new();

    for ev in events.into_iter().take(cfg.limit) {
        let time_range = if ev.all_day {
            "All day".to_string()
        } else {
            match (ev.start, ev.end) {
                (Some(s), Some(e)) => format!("{} - {}", s.format("%H:%M"), e.format("%H:%M")),
                (Some(s), None) => s.format("%H:%M").to_string(),
                _ => String::new(),
            }
        };

        let is_done = !ev.all_day && ev.end.is_some_and(|e| e < now);
        if is_done && !cfg.show_past {
            continue;
        }

        let is_now = !ev.all_day
            && ev.start.is_some_and(|s| s <= now)
            && ev.end.is_some_and(|e| e >= now);
        let mins_until = ev.start.map(|s| (s - now).num_minutes());
        let badge = if ev.all_day {
            Some("ALL DAY".to_string())
        } else if is_now {
            Some("NOW".to_string())
        } else if is_done {
            Some("DONE".to_string())
        } else if let Some(m) = mins_until
            && (0..=60).contains(&m)
        {
            Some(format!("IN {m}M"))
        } else {
            None
        };

        let mut sub_parts = Vec::new();
        if !time_range.is_empty() {
            sub_parts.push(time_range.clone());
        }
        if !ev.calendar_name.is_empty() {
            sub_parts.push(ev.calendar_name.clone());
        }
        if !ev.location.is_empty() {
            sub_parts.push(ev.location.clone());
        }

        let body = if !ev.description.trim().is_empty() {
            Some(ev.description.trim().to_string())
        } else {
            None
        };

        let item = DrawerItem {
            id: ev.id,
            title: ev.title.clone(),
            subtitle: sub_parts.join(" · "),
            badge,
            url: ev.meeting_url,
            body,
            send_text: Some(format!("[{time_range}] {}", ev.title)),
        };

        if ev.all_day {
            all_day.push(item);
        } else if is_now || mins_until.is_some_and(|m| (0..=60).contains(&m)) {
            now_next.push(item);
        } else {
            today.push(item);
        }
    }

    let mut sections = Vec::new();
    if !now_next.is_empty() {
        sections.push(DrawerSection {
            id: "now_next".to_string(),
            title: "Now / Next".to_string(),
            accent: Some("#ff9e64".to_string()),
            items: now_next,
        });
    }
    if !today.is_empty() {
        sections.push(DrawerSection {
            id: "today".to_string(),
            title: "Today".to_string(),
            accent: Some("#7aa2f7".to_string()),
            items: today,
        });
    }
    if !all_day.is_empty() {
        sections.push(DrawerSection {
            id: "all_day".to_string(),
            title: "All Day".to_string(),
            accent: Some("#9ece6a".to_string()),
            items: all_day,
        });
    }

    DrawerPluginView {
        title: "Calendar".to_string(),
        sections,
        error: None,
    }
}

#[tokio::main]
async fn main() {
    let mut input = String::new();
    let _ = std::io::stdin().take(64 * 1024).read_to_string(&mut input);
    let req: PluginRequest = if input.trim().is_empty() {
        PluginRequest::default()
    } else {
        serde_json::from_str(input.trim()).unwrap_or_default()
    };

    let events_res = match req.config.source.trim() {
        "google_calendar" => fetch_google_calendar_events(&req.config).await,
        "macos_calendar" | "" => fetch_macos_calendar_events(&req.config).await,
        other => Err(format!(
            "unknown calendar source '{other}' (expected 'macos_calendar' or 'google_calendar')"
        )),
    };

    let view = match events_res {
        Ok(events) => build_calendar_view(events, &req.config),
        Err(err) => DrawerPluginView {
            title: "Calendar".to_string(),
            sections: Vec::new(),
            error: Some(err),
        },
    };

    let out = serde_json::to_string(&view).unwrap_or_else(|e| {
        format!(
            "{{\"title\":\"Calendar\",\"sections\":[],\"error\":{}}}",
            serde_json::to_string(&e.to_string()).unwrap_or_else(|_| "\"json error\"".to_string())
        )
    });
    println!("{out}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_meeting_urls_from_text() {
        assert_eq!(
            extract_meeting_url(&["Room A", "Join: https://meet.google.com/abc-defg-hij,"]),
            "https://meet.google.com/abc-defg-hij"
        );
        assert_eq!(
            extract_meeting_url(&["https://company.zoom.us/j/123456789"]),
            "https://company.zoom.us/j/123456789"
        );
    }

    #[test]
    fn builds_sections_for_now_upcoming_and_all_day() {
        let now = Local::now();
        let cfg = CalendarPluginConfig::default();
        let events = vec![
            CalendarEvent {
                id: "1".to_string(),
                title: "Standup".to_string(),
                start: Some(now - chrono::Duration::minutes(5)),
                end: Some(now + chrono::Duration::minutes(25)),
                all_day: false,
                calendar_name: "Work".to_string(),
                location: String::new(),
                description: String::new(),
                meeting_url: "https://meet.google.com/aaa-bbbb-ccc".to_string(),
            },
            CalendarEvent {
                id: "2".to_string(),
                title: "Company Holiday".to_string(),
                start: None,
                end: None,
                all_day: true,
                calendar_name: "Personal".to_string(),
                location: String::new(),
                description: String::new(),
                meeting_url: String::new(),
            },
        ];
        let view = build_calendar_view(events, &cfg);
        assert_eq!(view.sections.len(), 2);
        assert_eq!(view.sections[0].id, "now_next");
        assert_eq!(view.sections[0].items[0].badge.as_deref(), Some("NOW"));
        assert_eq!(view.sections[1].id, "all_day");
    }
}
