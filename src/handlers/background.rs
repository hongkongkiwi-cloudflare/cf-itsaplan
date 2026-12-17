use std::collections::BTreeMap;

use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use worker::wasm_bindgen::JsValue;
use worker::{Env, Fetch, Headers, Method, Request, RequestInit};

use crate::auth::AuthUser;
use crate::util::{all, first, insert, run, var};

// ---------- Time helpers (UTC, epoch minute based) ----------

fn now_minutes() -> i64 {
    (worker::Date::now().as_millis() as i64).div_euclid(60_000)
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn format_iso(min: i64) -> String {
    let (y, mo, d) = civil_from_days(min.div_euclid(1440));
    let rem = min.rem_euclid(1440);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:00.000Z",
        y,
        mo,
        d,
        rem / 60,
        rem % 60
    )
}

fn parse_iso_minutes(s: &str) -> Option<i64> {
    if s.len() < 16 {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let mo: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    let h: i64 = s[11..13].parse().ok()?;
    let mi: i64 = s[14..16].parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 1440 + h * 60 + mi)
}

fn next_cycle_name(name: &str) -> String {
    let trimmed = name.trim_end();
    let mut from = trimmed.len();
    while from > 0 && trimmed.as_bytes()[from - 1].is_ascii_digit() {
        from -= 1;
    }
    if from == trimmed.len() {
        return format!("{name} 2");
    }
    match trimmed[from..].parse::<i64>() {
        Ok(n) => format!("{}{}", &trimmed[..from], n + 1),
        Err(_) => format!("{name} 2"),
    }
}

// ---------- Minimal 5-field cron ----------

struct CronSpec {
    minutes: Vec<u32>,
    hours: Vec<u32>,
    doms: Vec<u32>,
    months: Vec<u32>,
    dows: Vec<u32>,
    dom_any: bool,
    dow_any: bool,
}

fn parse_cron_field(raw: &str, min: u32, max: u32) -> Option<Vec<u32>> {
    let mut out: Vec<u32> = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().ok().filter(|n| *n > 0)?),
            None => (part, 1),
        };
        let (lo, hi) = if range == "*" || range == "?" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)
        } else {
            let v = range.parse::<u32>().ok()?;
            (v, v)
        };
        if lo > hi || lo < min || hi > max {
            return None;
        }
        let mut v = lo;
        while v <= hi {
            out.push(v);
            v += step;
        }
    }
    out.sort_unstable();
    out.dedup();
    Some(out)
}

fn parse_cron(expr: &str) -> Option<CronSpec> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return None;
    }
    let minutes = parse_cron_field(fields[0], 0, 59)?;
    let hours = parse_cron_field(fields[1], 0, 23)?;
    let doms = parse_cron_field(fields[2], 1, 31)?;
    let months = parse_cron_field(fields[3], 1, 12)?;
    let mut dows = parse_cron_field(fields[4], 0, 7)?;
    for d in dows.iter_mut() {
        if *d == 7 {
            *d = 0;
        }
    }
    dows.sort_unstable();
    dows.dedup();
    let dom_any = fields[2].trim() == "*" || fields[2].trim() == "?";
    let dow_any = fields[4].trim() == "*" || fields[4].trim() == "?";
    Some(CronSpec {
        minutes,
        hours,
        doms,
        months,
        dows,
        dom_any,
        dow_any,
    })
}

fn cron_next(spec: &CronSpec, from_min: i64) -> Option<i64> {
    let start_day = from_min.div_euclid(1440);
    for offset in 0..=731 {
        let day = start_day + offset;
        let (_y, month, dom) = civil_from_days(day);
        if !spec.months.contains(&month) {
            continue;
        }
        let dow = ((day + 4).rem_euclid(7)) as u32;
        let dom_ok = spec.doms.contains(&dom);
        let dow_ok = spec.dows.contains(&dow);
        let day_ok = if spec.dom_any && spec.dow_any {
            true
        } else if spec.dom_any {
            dow_ok
        } else if spec.dow_any {
            dom_ok
        } else {
            dom_ok || dow_ok
        };
        if !day_ok {
            continue;
        }
        for h in &spec.hours {
            for m in &spec.minutes {
                let candidate = day * 1440 + (*h as i64) * 60 + (*m as i64);
                if candidate > from_min {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

pub fn next_run_iso(cron: &str) -> Option<String> {
    let spec = parse_cron(cron)?;
    cron_next(&spec, now_minutes()).map(format_iso)
}

// ---------- Jobs ----------

pub async fn run_scheduled(env: &Env) {
    let tenants = crate::handlers::tenants::tenant_routes(env).await;
    for (id, route) in tenants {
        crate::util::set_tenant_route(route);
        run_tenant_jobs(env).await;
        crate::util::clear_tenant_route();
        if let Err(e) = crate::handlers::tenants::refresh_storage_for(env, &id).await {
            worker::console_error!("scheduled storage check failed for {}: {}", id, e.message);
        }
    }
}

async fn run_tenant_jobs(env: &Env) {
    if let Err(e) = cleanup_expired(env).await {
        worker::console_error!("scheduled cleanup failed: {}", e.message);
    }
    if let Err(e) = auto_archive(env).await {
        worker::console_error!("scheduled auto-archive failed: {}", e.message);
    }
    if let Err(e) = roll_over_cycles(env).await {
        worker::console_error!("scheduled cycle rollover failed: {}", e.message);
    }
    if let Err(e) = enqueue_due_schedules(env).await {
        worker::console_error!("scheduled agent schedules failed: {}", e.message);
    }
    if let Err(e) = process_import_jobs(env).await {
        worker::console_error!("scheduled import jobs failed: {}", e.message);
    }
    if let Err(e) = process_agent_chats(env).await {
        worker::console_error!("scheduled agent chats failed: {}", e.message);
    }
    if let Err(e) = crate::handlers::platform::retry_due_webhooks(env).await {
        worker::console_error!("scheduled webhook retries failed: {}", e.message);
    }
    if let Err(e) = notify_due_snoozes(env).await {
        worker::console_error!("scheduled snooze reminders failed: {}", e.message);
    }
}

async fn notify_due_snoozes(env: &Env) -> Result<(), crate::error::ApiError> {
    #[derive(Deserialize)]
    struct Row {
        id: i64,
        user_id: String,
        project_id: Option<i64>,
        title: String,
        body: String,
    }
    let rows: Vec<Row> = all(
        env,
        "SELECT id, user_id, project_id, title, body FROM notification WHERE snoozed_until IS NOT NULL AND snoozed_until <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now') AND read_at IS NULL AND snooze_notified_at IS NULL LIMIT 100",
        &[],
    )
    .await?;
    for row in rows {
        run(
            env,
            "UPDATE notification SET snoozed_until = NULL, snooze_notified_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
            &[row.id.into()],
        )
        .await?;
        if let Some(pid) = row.project_id {
            let _ = crate::handlers::extras::bump_inbox(env, pid, &row.user_id).await;
        }
        crate::handlers::notify::deliver_user(env, &row.user_id, &row.title, &row.body).await;
    }
    Ok(())
}

async fn cleanup_expired(env: &Env) -> Result<(), crate::error::ApiError> {
    let now = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
    run(
        env,
        &format!("DELETE FROM session WHERE expires_at <= {now}"),
        &[],
    )
    .await?;
    run(
        env,
        &format!("DELETE FROM api_key WHERE expires_at IS NOT NULL AND expires_at <= {now}"),
        &[],
    )
    .await?;
    run(
        env,
        &format!("DELETE FROM share_link WHERE expires_at IS NOT NULL AND expires_at <= {now}"),
        &[],
    )
    .await?;
    run(
        env,
        "DELETE FROM link_preview WHERE fetched_at IS NOT NULL AND fetched_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-7 days')",
        &[],
    )
    .await?;
    run(
        env,
        &format!("DELETE FROM oauth_code WHERE expires_at <= {now}"),
        &[],
    )
    .await?;
    run(
        env,
        &format!("DELETE FROM oauth_token WHERE expires_at <= {now}"),
        &[],
    )
    .await?;
    Ok(())
}

#[derive(Deserialize)]
struct SettingRow {
    project_id: i64,
    value: String,
}

#[derive(Deserialize)]
struct IssueRef {
    id: i64,
    project_id: i64,
}

async fn auto_archive(env: &Env) -> Result<(), crate::error::ApiError> {
    let settings: Vec<SettingRow> = all(
        env,
        "SELECT project_id, value FROM project_setting WHERE key = 'auto_archive'",
        &[],
    )
    .await?;
    for setting in settings {
        let value: Value = serde_json::from_str(&setting.value).unwrap_or_else(|_| json!({}));
        let completed = value
            .get("completedDays")
            .and_then(|v| v.as_i64())
            .filter(|d| *d > 0);
        let canceled = value
            .get("canceledDays")
            .and_then(|v| v.as_i64())
            .filter(|d| *d > 0);
        for (state, days) in [("completed", completed), ("canceled", canceled)] {
            let Some(days) = days else { continue };
            let modifier = format!("-{days} days");
            let rows: Vec<IssueRef> = all(
                env,
                "SELECT i.id, i.project_id FROM issue i JOIN \"column\" c ON c.id = i.column_id JOIN project p ON p.id = i.project_id WHERE i.project_id = ? AND i.archived_at IS NULL AND p.archived_at IS NULL AND c.state_type = ? AND i.updated_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?)",
                &[setting.project_id.into(), state.into(), modifier.into()],
            )
            .await?;
            for row in rows {
                run(
                    env,
                    "UPDATE issue SET archived_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                    &[row.id.into()],
                )
                .await?;
                run(
                    env,
                    "INSERT INTO issue_activity (issue_id, actor_user_id, action) VALUES (?, NULL, 'archived')",
                    &[row.id.into()],
                )
                .await?;
                let _ = crate::handlers::bump_scope(
                    env,
                    &format!("board:{}", row.project_id),
                    row.project_id,
                )
                .await;
                crate::handlers::platform::emit_issue_event(
                    env,
                    row.project_id,
                    "issue.updated",
                    row.id,
                )
                .await;
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct CycleRow {
    id: i64,
    project_id: i64,
    name: String,
    starts_at: Option<String>,
    ends_at: Option<String>,
}

#[derive(Deserialize)]
struct IdRow {
    id: i64,
}

#[derive(Deserialize)]
struct ProjectFlags {
    archived_at: Option<String>,
    cycles_enabled: i64,
}

async fn roll_over_cycles(env: &Env) -> Result<(), crate::error::ApiError> {
    let cycles: Vec<CycleRow> = all(
        env,
        "SELECT id, project_id, name, starts_at, ends_at FROM cycle WHERE ends_at IS NOT NULL AND substr(ends_at, 1, 10) < date('now') ORDER BY id LIMIT 50",
        &[],
    )
    .await?;
    for cycle in cycles {
        let project: Option<ProjectFlags> = first(
            env,
            "SELECT archived_at, cycles_enabled FROM project WHERE id = ?",
            &[cycle.project_id.into()],
        )
        .await?;
        let Some(project) = project else { continue };
        if project.archived_at.is_some() || project.cycles_enabled == 0 {
            continue;
        }
        let open: Vec<IdRow> = all(
            env,
            "SELECT i.id FROM issue i JOIN \"column\" c ON c.id = i.column_id WHERE i.cycle_id = ? AND i.archived_at IS NULL AND c.state_type NOT IN ('completed', 'canceled') ORDER BY i.id",
            &[cycle.id.into()],
        )
        .await?;
        if open.is_empty() {
            continue;
        }
        let ended_date = cycle
            .ends_at
            .as_deref()
            .map(|s| s.chars().take(10).collect::<String>())
            .unwrap_or_default();
        let next: Option<IdRow> = first(
            env,
            "SELECT id FROM cycle WHERE project_id = ? AND id <> ? AND substr(COALESCE(starts_at, ''), 1, 10) > ? ORDER BY starts_at, id LIMIT 1",
            &[
                cycle.project_id.into(),
                cycle.id.into(),
                ended_date.clone().into(),
            ],
        )
        .await?;
        let target_id = match next {
            Some(row) => row.id,
            None => {
                let today_min = now_minutes();
                let (y, mo, d) = civil_from_days(today_min.div_euclid(1440));
                let today = format!("{y:04}-{mo:02}-{d:02}");
                let length = match (
                    cycle.starts_at.as_deref().and_then(parse_iso_minutes),
                    cycle.ends_at.as_deref().and_then(parse_iso_minutes),
                ) {
                    (Some(start), Some(end)) if end > start => (end - start) / 1440,
                    _ => 14,
                };
                let end_day = days_from_civil(y, mo, d) + length;
                let (ey, emo, ed) = civil_from_days(end_day);
                let ends_at = format!("{ey:04}-{emo:02}-{ed:02}");
                #[derive(Deserialize)]
                struct NumberRow {
                    max_number: Option<i64>,
                }
                let number = first::<NumberRow>(
                    env,
                    "SELECT MAX(number) AS max_number FROM cycle WHERE project_id = ?",
                    &[cycle.project_id.into()],
                )
                .await?
                .and_then(|r| r.max_number)
                .unwrap_or(0)
                    + 1;
                insert(
                    env,
                    "INSERT INTO cycle (project_id, name, number, starts_at, ends_at) VALUES (?, ?, ?, ?, ?)",
                    &[
                        cycle.project_id.into(),
                        next_cycle_name(&cycle.name).into(),
                        number.into(),
                        today.into(),
                        ends_at.into(),
                    ],
                )
                .await?
            }
        };
        let mut moved = 0usize;
        for row in &open {
            run(
                env,
                "UPDATE issue SET cycle_id = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                &[target_id.into(), row.id.into()],
            )
            .await?;
            moved += 1;
        }
        if moved > 0 {
            let _ = crate::handlers::bump_scope(
                env,
                &format!("board:{}", cycle.project_id),
                cycle.project_id,
            )
            .await;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct ScheduleRow {
    id: i64,
    agent_id: i64,
    project_id: Option<i64>,
    prompt: String,
    cron: String,
    next_run_at: Option<String>,
}

async fn enqueue_due_schedules(env: &Env) -> Result<(), crate::error::ApiError> {
    let now = now_minutes();
    let rows: Vec<ScheduleRow> = all(
        env,
        "SELECT s.id, s.agent_id, s.project_id, s.prompt, s.cron, s.next_run_at FROM agent_schedule s JOIN agent a ON a.id = s.agent_id JOIN project p ON p.id = s.project_id WHERE s.enabled = 1 AND a.enabled = 1 AND p.archived_at IS NULL AND (s.next_run_at IS NULL OR s.next_run_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ORDER BY s.id LIMIT 50",
        &[],
    )
    .await?;
    for row in rows {
        let Some(spec) = parse_cron(&row.cron) else {
            run(
                env,
                "UPDATE agent_schedule SET enabled = 0 WHERE id = ?",
                &[row.id.into()],
            )
            .await?;
            continue;
        };
        let next = match cron_next(&spec, now) {
            Some(m) => format_iso(m),
            None => {
                run(
                    env,
                    "UPDATE agent_schedule SET enabled = 0 WHERE id = ?",
                    &[row.id.into()],
                )
                .await?;
                continue;
            }
        };
        let due = row
            .next_run_at
            .as_deref()
            .and_then(parse_iso_minutes)
            .map(|m| m <= now)
            .unwrap_or(false);
        if !due {
            run(
                env,
                "UPDATE agent_schedule SET next_run_at = ? WHERE id = ?",
                &[next.into(), row.id.into()],
            )
            .await?;
            continue;
        }
        let content = if row.prompt.trim().is_empty() {
            "Scheduled run".to_string()
        } else {
            row.prompt.clone()
        };
        let message_id = insert(
            env,
            "INSERT INTO agent_chat_message (agent_id, project_id, user_id, role, content, status) VALUES (?, ?, NULL, 'user', ?, 'queued')",
            &[
                row.agent_id.into(),
                row.project_id.into(),
                content.clone().into(),
            ],
        )
        .await?;
        let due_at = row.next_run_at.clone().unwrap_or_else(|| format_iso(now));
        run(
            env,
            "UPDATE agent_schedule SET last_run_at = ?, next_run_at = ? WHERE id = ?",
            &[due_at.into(), next.into(), row.id.into()],
        )
        .await?;
        let _ = insert(
            env,
            "INSERT INTO agent_chat_event (message_id, kind, data) VALUES (?, 'status', ?)",
            &[
                message_id.into(),
                json!({ "status": "queued", "scheduleId": row.id })
                    .to_string()
                    .into(),
            ],
        )
        .await;
    }
    Ok(())
}

// ---------- Import jobs ----------

#[derive(Deserialize)]
struct ImportJobRow {
    id: i64,
    project_id: i64,
    source: String,
    config: String,
}

fn str_field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = value.get(*key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return Some(s.trim());
            }
        }
    }
    None
}

async fn ensure_column(
    env: &Env,
    project_id: i64,
    name: &str,
    state_type: &str,
    position: f64,
) -> Result<i64, crate::error::ApiError> {
    let existing: Option<IdRow> = first(
        env,
        "SELECT id FROM \"column\" WHERE project_id = ? AND name = ?",
        &[project_id.into(), name.into()],
    )
    .await?;
    if let Some(row) = existing {
        return Ok(row.id);
    }
    let state = match state_type {
        "backlog" | "unstarted" | "started" | "completed" | "canceled" => state_type,
        _ => "unstarted",
    };
    insert(
        env,
        "INSERT INTO \"column\" (project_id, name, position, state_type) VALUES (?, ?, ?, ?)",
        &[
            project_id.into(),
            name.into(),
            position.into(),
            state.into(),
        ],
    )
    .await
}

async fn ensure_named(
    env: &Env,
    table: &str,
    project_id: i64,
    name: &str,
) -> Result<i64, crate::error::ApiError> {
    let existing: Option<IdRow> = first(
        env,
        &format!("SELECT id FROM {table} WHERE project_id = ? AND name = ?"),
        &[project_id.into(), name.into()],
    )
    .await?;
    if let Some(row) = existing {
        return Ok(row.id);
    }
    insert(
        env,
        &format!("INSERT INTO {table} (project_id, name) VALUES (?, ?)"),
        &[project_id.into(), name.into()],
    )
    .await
}

async fn process_import_jobs(env: &Env) -> Result<(), crate::error::ApiError> {
    let jobs: Vec<ImportJobRow> = all(
        env,
        "SELECT id, project_id, source, config FROM import_job WHERE status = 'pending' ORDER BY id LIMIT 5",
        &[],
    )
    .await?;
    for job in jobs {
        match import_job(env, &job).await {
            Ok((processed, total, done)) => {
                let status = if done { "completed" } else { "pending" };
                run(
                    env,
                    "UPDATE import_job SET status = ?, total = ?, processed = ?, error = NULL, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                    &[status.into(), total.into(), processed.into(), job.id.into()],
                )
                .await?;
            }
            Err(message) => {
                run(
                    env,
                    "UPDATE import_job SET status = 'failed', error = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                    &[message.into(), job.id.into()],
                )
                .await?;
            }
        }
    }
    Ok(())
}

async fn http_json(
    url: &str,
    method: Method,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> Result<Value, String> {
    let mut h = Headers::new();
    let _ = h.set("accept", "application/json");
    if body.is_some() {
        let _ = h.set("content-type", "application/json");
    }
    for (name, value) in headers {
        let _ = h.set(name, value);
    }
    let mut init = RequestInit::new();
    init.with_method(method).with_headers(h);
    if let Some(text) = body {
        init.with_body(Some(JsValue::from_str(&text)));
    }
    let request = Request::new_with_init(url, &init).map_err(|e| e.to_string())?;
    let mut resp = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status_code();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "Source HTTP {status}: {}",
            text.chars().take(300).collect::<String>()
        ));
    }
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&text).map_err(|e| format!("Invalid source JSON: {e}"))
}

fn linear_state_type(raw: &str) -> &'static str {
    match raw.to_lowercase().as_str() {
        "backlog" => "backlog",
        "started" | "inprogress" | "in_progress" => "started",
        "completed" | "done" => "completed",
        "canceled" | "cancelled" => "canceled",
        _ => "unstarted",
    }
}

fn trello_state_type(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    if lower.contains("done") || lower.contains("complete") {
        "completed"
    } else if lower.contains("cancel") {
        "canceled"
    } else if lower.contains("progress") || lower.contains("doing") || lower.contains("review") {
        "started"
    } else if lower.contains("backlog") || lower.contains("idea") {
        "backlog"
    } else {
        "unstarted"
    }
}

async fn remote_plane(config: &Value) -> Result<Value, String> {
    let base = str_field(config, &["baseUrl", "base_url"]).ok_or("baseUrl is required")?;
    let token =
        str_field(config, &["apiToken", "api_token", "token"]).ok_or("apiToken is required")?;
    let slug = str_field(config, &["workspaceSlug", "workspace_slug"])
        .ok_or("workspaceSlug is required")?;
    let project = str_field(config, &["planeProjectId", "plane_project_id"])
        .ok_or("planeProjectId is required")?;
    let root = format!(
        "{}/api/v1/workspaces/{}/projects/{}",
        base.trim_end_matches('/'),
        slug,
        project
    );
    let auth = [("x-api-key", token)];
    let states_val = http_json(
        &format!("{root}/states/?per_page=100"),
        Method::Get,
        &auth,
        None,
    )
    .await?;
    let state_rows: Vec<Value> = match &states_val {
        Value::Array(items) => items.clone(),
        _ => states_val
            .get("results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
    };
    let mut columns: Vec<Value> = Vec::new();
    let mut state_to_column: std::collections::HashMap<String, (i64, String)> =
        std::collections::HashMap::new();
    for (index, state) in state_rows.iter().enumerate() {
        let name = str_field(state, &["name"]).unwrap_or("Unnamed");
        let group = str_field(state, &["group", "state_group", "category"]).unwrap_or("unstarted");
        let state_type = linear_state_type(group);
        let id = index as i64;
        columns.push(
            json!({ "id": id, "name": name, "stateType": state_type, "position": index as f64 }),
        );
        if let Some(sid) = str_field(state, &["id"]) {
            state_to_column.insert(sid.to_string(), (id, name.to_string()));
        }
    }
    let labels_val = http_json(
        &format!("{root}/labels/?per_page=100"),
        Method::Get,
        &auth,
        None,
    )
    .await?;
    let label_rows: Vec<Value> = match &labels_val {
        Value::Array(items) => items.clone(),
        _ => labels_val
            .get("results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
    };
    let mut labels: Vec<Value> = Vec::new();
    let mut label_names: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for label in &label_rows {
        if let Some(name) = str_field(label, &["name"]) {
            labels.push(json!({ "name": name }));
            if let Some(id) = str_field(label, &["id"]) {
                label_names.insert(id.to_string(), name.to_string());
            }
        }
    }
    let mut issues: Vec<Value> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let mut url = format!("{root}/issues/?per_page=100&expand=state,labels");
        if let Some(c) = &cursor {
            url.push_str(&format!("&cursor={c}"));
        }
        let page = http_json(&url, Method::Get, &auth, None).await?;
        let items: Vec<Value> = match &page {
            Value::Array(items) => items.clone(),
            _ => page
                .get("results")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default(),
        };
        for item in &items {
            let title = str_field(item, &["name", "title"]).unwrap_or("");
            if title.is_empty() {
                continue;
            }
            let description = str_field(
                item,
                &["description_stripped", "description_html", "description"],
            )
            .unwrap_or("");
            let priority = match str_field(item, &["priority"]).unwrap_or("none") {
                "urgent" => "urgent",
                "high" => "high",
                "medium" => "medium",
                "low" => "low",
                _ => "none",
            };
            let state_id = item
                .get("state")
                .and_then(|s| {
                    s.as_str()
                        .map(String::from)
                        .or_else(|| str_field(s, &["id"]).map(String::from))
                })
                .or_else(|| str_field(item, &["state_id", "state"]).map(String::from));
            let column = state_id
                .as_deref()
                .and_then(|id| state_to_column.get(id))
                .cloned();
            let issue_labels: Vec<String> = item
                .get("labels")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|l| {
                            l.as_str().map(String::from).or_else(|| {
                                str_field(l, &["id"]).and_then(|id| label_names.get(id).cloned())
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut entry = json!({
                "title": title,
                "description": description,
                "priority": priority,
                "columnName": column.as_ref().map(|c| c.1.clone()),
                "columnId": column.as_ref().map(|c| c.0),
                "labels": issue_labels,
            });
            if let Some(iid) = str_field(item, &["id"]) {
                entry["externalId"] = json!(iid);
                let list = |value: Value| -> Vec<Value> {
                    match value {
                        Value::Array(items) => items,
                        other => other
                            .get("results")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default(),
                    }
                };
                if let Ok(value) = http_json(
                    &format!("{root}/issues/{iid}/comments/?per_page=100"),
                    Method::Get,
                    &auth,
                    None,
                )
                .await
                {
                    let comments: Vec<Value> = list(value)
                        .into_iter()
                        .filter_map(|c| {
                            let body = str_field(&c, &["comment_stripped", "comment_html", "comment"])?;
                            Some(json!({
                                "body": body,
                                "authorName": str_field(&c, &["actor_detail.name", "created_by_name"]).unwrap_or_default(),
                                "createdAt": str_field(&c, &["created_at"]),
                            }))
                        })
                        .collect();
                    entry["comments"] = json!(comments);
                }
                if let Ok(value) = http_json(
                    &format!("{root}/issues/{iid}/attachments/?per_page=100"),
                    Method::Get,
                    &auth,
                    None,
                )
                .await
                {
                    let attachments: Vec<Value> = list(value)
                        .into_iter()
                        .filter_map(|a| {
                            let url = str_field(&a, &["asset", "url", "file"])?;
                            Some(json!({
                                "name": str_field(&a, &["name", "attributes.name"]).unwrap_or_else(|| "attachment".into()),
                                "url": url,
                                "contentType": str_field(&a, &["mime_type", "content_type", "attributes.mime_type"]),
                            }))
                        })
                        .collect();
                    entry["attachments"] = json!(attachments);
                }
            }
            issues.push(entry);
        }
        let next = page
            .get("next_cursor")
            .and_then(|v| v.as_str())
            .map(String::from);
        let more = page
            .get("next_page_results")
            .and_then(|v| v.as_bool())
            .unwrap_or(next.is_some());
        if !more || next.is_none() || next == cursor {
            break;
        }
        cursor = next;
    }
    Ok(json!({ "columns": columns, "labels": labels, "issues": issues }))
}

async fn remote_linear(config: &Value) -> Result<Value, String> {
    let token =
        str_field(config, &["apiToken", "api_token", "token"]).ok_or("apiToken is required")?;
    let team_id = str_field(config, &["teamId", "team_id"]).ok_or("teamId is required")?;
    let project_filter = str_field(config, &["projectFilter", "project_filter"]).unwrap_or("none");
    let project_id = str_field(config, &["projectId", "project_id"]);
    let url = "https://api.linear.app/graphql";
    let auth = [("authorization", token)];
    let states_body = json!({
        "query": "query TeamStates($teamId: String!) { team(id: $teamId) { states(first: 100) { nodes { id name type } } labels(first: 100) { nodes { id name } } } }",
        "variables": { "teamId": team_id }
    })
    .to_string();
    let states_resp = http_json(url, Method::Post, &auth, Some(states_body)).await?;
    if let Some(errors) = states_resp.get("errors") {
        return Err(format!("Linear GraphQL error: {errors}"));
    }
    let team = states_resp
        .get("data")
        .and_then(|d| d.get("team"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let state_rows = team
        .get("states")
        .and_then(|s| s.get("nodes"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut columns: Vec<Value> = Vec::new();
    let mut state_to_column: std::collections::HashMap<String, (i64, String)> =
        std::collections::HashMap::new();
    for (index, state) in state_rows.iter().enumerate() {
        let name = str_field(state, &["name"]).unwrap_or("Unnamed");
        let state_type = linear_state_type(str_field(state, &["type"]).unwrap_or("unstarted"));
        let id = index as i64;
        columns.push(
            json!({ "id": id, "name": name, "stateType": state_type, "position": index as f64 }),
        );
        if let Some(sid) = str_field(state, &["id"]) {
            state_to_column.insert(sid.to_string(), (id, name.to_string()));
        }
    }
    let label_rows = team
        .get("labels")
        .and_then(|s| s.get("nodes"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut labels: Vec<Value> = Vec::new();
    let mut label_names: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for label in &label_rows {
        if let Some(name) = str_field(label, &["name"]) {
            labels.push(json!({ "name": name }));
            if let Some(id) = str_field(label, &["id"]) {
                label_names.insert(id.to_string(), name.to_string());
            }
        }
    }
    let mut filter = json!({ "team": { "id": { "eq": team_id } } });
    if project_filter == "project" {
        if let Some(pid) = project_id {
            filter["project"] = json!({ "id": { "eq": pid } });
        }
    } else {
        filter["project"] = json!({ "null": true });
    }
    let mut issues: Vec<Value> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let body = json!({
            "query": "query Issues($filter: IssueFilter!, $after: String) { issues(first: 100, after: $after, filter: $filter) { nodes { id identifier title description priority trashed state { id name type } labels { nodes { id name } } comments(first: 50) { nodes { body createdAt user { name } } } attachments(first: 20) { nodes { title url } } relations(first: 20) { nodes { type relatedIssue { identifier } } } } pageInfo { hasNextPage endCursor } } }",
            "variables": { "filter": filter, "after": cursor }
        })
        .to_string();
        let resp = http_json(url, Method::Post, &auth, Some(body)).await?;
        if let Some(errors) = resp.get("errors") {
            return Err(format!("Linear GraphQL error: {errors}"));
        }
        let connection = resp
            .get("data")
            .and_then(|d| d.get("issues"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let nodes = connection
            .get("nodes")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for node in &nodes {
            if node
                .get("trashed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                continue;
            }
            let title = str_field(node, &["title"]).unwrap_or("");
            if title.is_empty() {
                continue;
            }
            let priority = match node.get("priority").and_then(|v| v.as_i64()).unwrap_or(0) {
                1 => "urgent",
                2 => "high",
                3 => "medium",
                4 => "low",
                _ => "none",
            };
            let state = node.get("state").cloned().unwrap_or_else(|| json!({}));
            let column = str_field(&state, &["id"])
                .and_then(|id| state_to_column.get(id))
                .cloned();
            let issue_labels: Vec<String> = node
                .get("labels")
                .and_then(|l| l.get("nodes"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|l| str_field(l, &["name"]).map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let comments: Vec<Value> = node
                .get("comments")
                .and_then(|c| c.get("nodes"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let body = str_field(c, &["body"])?;
                            Some(json!({
                                "body": body,
                                "authorName": c.get("user").and_then(|u| u.get("name")).and_then(|v| v.as_str()).unwrap_or(""),
                                "createdAt": str_field(c, &["createdAt"]),
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let attachments: Vec<Value> = node
                .get("attachments")
                .and_then(|a| a.get("nodes"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| {
                            let url = str_field(a, &["url"])?;
                            Some(json!({
                                "name": str_field(a, &["title"]).unwrap_or_else(|| "attachment".into()),
                                "url": url,
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let relations: Vec<Value> = node
                .get("relations")
                .and_then(|r| r.get("nodes"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|r| {
                            let target = r
                                .get("relatedIssue")
                                .and_then(|i| i.get("identifier"))
                                .and_then(|v| v.as_str())?;
                            Some(json!({
                                "kind": str_field(r, &["type"]).unwrap_or_else(|| "relates".into()),
                                "identifier": target,
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            issues.push(json!({
                "title": title,
                "description": str_field(node, &["description"]).unwrap_or(""),
                "priority": priority,
                "columnName": column.as_ref().map(|c| c.1.clone()),
                "columnId": column.as_ref().map(|c| c.0),
                "labels": issue_labels,
                "externalId": str_field(node, &["identifier"]),
                "comments": comments,
                "attachments": attachments,
                "relations": relations,
            }));
        }
        let info = connection
            .get("pageInfo")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let more = info
            .get("hasNextPage")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let next = info
            .get("endCursor")
            .and_then(|v| v.as_str())
            .map(String::from);
        if !more || next.is_none() || next == cursor {
            break;
        }
        cursor = next;
    }
    Ok(json!({ "columns": columns, "labels": labels, "issues": issues }))
}

async fn remote_trello(config: &Value) -> Result<Value, String> {
    let key = str_field(config, &["apiKey", "api_key"]).ok_or("apiKey is required")?;
    let token =
        str_field(config, &["apiToken", "api_token", "token"]).ok_or("apiToken is required")?;
    let board = str_field(config, &["boardId", "board_id"]).ok_or("boardId is required")?;
    let archived = str_field(config, &["archivedCards", "archived_cards"]).unwrap_or("skip");
    let base = "https://api.trello.com/1";
    let query = format!("key={key}&token={token}");
    let lists = http_json(
        &format!("{base}/boards/{board}/lists?{query}&fields=name,closed,pos"),
        Method::Get,
        &[],
        None,
    )
    .await?;
    let list_rows = lists.as_array().cloned().unwrap_or_default();
    let mut columns: Vec<Value> = Vec::new();
    let mut list_to_column: std::collections::HashMap<String, (i64, String, bool)> =
        std::collections::HashMap::new();
    for (index, list) in list_rows.iter().enumerate() {
        let name = str_field(list, &["name"]).unwrap_or("Unnamed");
        let closed = list
            .get("closed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let state_type = trello_state_type(name);
        let id = index as i64;
        columns.push(
            json!({ "id": id, "name": name, "stateType": state_type, "position": index as f64 }),
        );
        if let Some(lid) = str_field(list, &["id"]) {
            list_to_column.insert(lid.to_string(), (id, name.to_string(), closed));
        }
    }
    let labels_val = http_json(
        &format!("{base}/boards/{board}/labels?{query}&fields=name"),
        Method::Get,
        &[],
        None,
    )
    .await?;
    let label_rows = labels_val.as_array().cloned().unwrap_or_default();
    let mut labels: Vec<Value> = Vec::new();
    let mut label_names: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for label in &label_rows {
        if let Some(name) = str_field(label, &["name"]) {
            labels.push(json!({ "name": name }));
            if let Some(id) = str_field(label, &["id"]) {
                label_names.insert(id.to_string(), name.to_string());
            }
        }
    }
    let cards = http_json(
        &format!("{base}/boards/{board}/cards?{query}&fields=name,desc,closed,idList,idLabels,pos&actions=commentCard&attachments=true"),
        Method::Get,
        &[],
        None,
    )
    .await?;
    let card_rows = cards.as_array().cloned().unwrap_or_default();
    let mut issues: Vec<Value> = Vec::new();
    for card in &card_rows {
        let title = str_field(card, &["name"]).unwrap_or("");
        if title.is_empty() {
            continue;
        }
        let closed = card
            .get("closed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let list_id = str_field(card, &["idList"]).unwrap_or("");
        let list = list_to_column.get(list_id);
        let list_closed = list.map(|l| l.2).unwrap_or(false);
        let is_archived = closed || list_closed;
        if is_archived && archived != "archive" {
            continue;
        }
        let issue_labels: Vec<String> = card
            .get("idLabels")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|l| l.as_str().and_then(|id| label_names.get(id).cloned()))
                    .collect()
            })
            .unwrap_or_default();
        let comments: Vec<Value> = card
            .get("actions")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|a| a.get("type").and_then(|t| t.as_str()) == Some("commentCard"))
                    .filter_map(|a| {
                        let body = a.get("data").and_then(|d| d.get("text")).and_then(|t| t.as_str())?;
                        Some(json!({
                            "body": body,
                            "authorName": a.get("memberCreator").and_then(|m| m.get("fullName")).and_then(|v| v.as_str()).unwrap_or(""),
                            "createdAt": a.get("date").and_then(|v| v.as_str()),
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let attachments: Vec<Value> = card
            .get("attachments")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        let url = str_field(a, &["url"])?;
                        Some(json!({
                            "name": str_field(a, &["name"]).unwrap_or_else(|| "attachment".into()),
                            "url": url,
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        issues.push(json!({
            "title": title,
            "description": str_field(card, &["desc"]).unwrap_or(""),
            "priority": "none",
            "columnName": list.map(|l| l.1.clone()),
            "columnId": list.map(|l| l.0),
            "labels": issue_labels,
            "archived": is_archived,
            "externalId": str_field(card, &["id"]),
            "comments": comments,
            "attachments": attachments,
        }));
    }
    Ok(json!({ "columns": columns, "labels": labels, "issues": issues }))
}

async fn build_remote_payload(config: &Value, source: &str) -> Result<Value, String> {
    match source {
        "plane" => remote_plane(config).await,
        "linear" => remote_linear(config).await,
        "trello" => remote_trello(config).await,
        other => Err(format!("Import source \"{other}\" has no issues")),
    }
}

async fn fetch_import_attachment(url: &str) -> Result<Vec<u8>, String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or("Attachment URL must be http or https")?;
    let host = rest.split(['/', ':']).next().unwrap_or("");
    if host.is_empty() || crate::handlers::platform::is_private_host(host) {
        return Err("Attachment host is not allowed".into());
    }
    let mut headers = Headers::new();
    let _ = headers.set("user-agent", "itsaplan-import/0.1");
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    let request = Request::new_with_init(url, &init).map_err(|e| e.to_string())?;
    let mut resp = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status_code();
    if !(200..300).contains(&status) {
        return Err(format!("Attachment HTTP {status}"));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > 10 * 1024 * 1024 {
        return Err("Attachment is larger than 10 MB".into());
    }
    Ok(bytes)
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(scalar_text).collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(", "))
            }
        }
        _ => None,
    }
}

async fn ensure_import_custom_field(env: &Env, project_id: i64, name: &str) -> Result<i64, String> {
    #[derive(Deserialize)]
    struct IdRow {
        id: i64,
    }
    let existing: Option<IdRow> = first(
        env,
        "SELECT id FROM custom_field WHERE project_id = ? AND name = ? ORDER BY id LIMIT 1",
        &[project_id.into(), name.into()],
    )
    .await
    .map_err(|e| e.message)?;
    if let Some(row) = existing {
        return Ok(row.id);
    }
    insert(
        env,
        "INSERT INTO custom_field (project_id, name, field_type) VALUES (?, ?, 'text')",
        &[project_id.into(), name.into()],
    )
    .await
    .map_err(|e| e.message)
}

async fn import_job(env: &Env, job: &ImportJobRow) -> Result<(i64, i64, bool), String> {
    let raw_config: Value =
        serde_json::from_str(&job.config).map_err(|e| format!("Invalid job config: {e}"))?;
    let config = crate::secrets::decrypt_config(env, &raw_config);
    let base_payload = config
        .get("data")
        .or_else(|| config.get("payload"))
        .unwrap_or(&config);
    let remote_payload;
    let payload = if base_payload
        .get("issues")
        .and_then(|v| v.as_array())
        .is_some()
    {
        base_payload
    } else {
        remote_payload = build_remote_payload(&config, &job.source).await?;
        &remote_payload
    };

    #[derive(Deserialize)]
    struct ColumnRow {
        id: i64,
        name: String,
        state_type: String,
    }
    let columns: Vec<ColumnRow> = all(
        env,
        "SELECT id, name, state_type FROM \"column\" WHERE project_id = ? ORDER BY position, id",
        &[job.project_id.into()],
    )
    .await
    .map_err(|e| e.message)?;
    let default_column = columns
        .first()
        .map(|c| c.id)
        .ok_or("Project has no columns")?;
    let mut column_map: std::collections::HashMap<i64, i64> =
        columns.iter().map(|c| (c.id, c.id)).collect();
    let mut column_by_name: std::collections::HashMap<String, i64> = columns
        .iter()
        .map(|c| (c.name.to_lowercase(), c.id))
        .collect();

    if let Some(list) = payload.get("columns").and_then(|v| v.as_array()) {
        for item in list {
            let Some(name) = str_field(item, &["name"]) else {
                continue;
            };
            let state_type = str_field(item, &["stateType", "state_type"]).unwrap_or("unstarted");
            let position = item.get("position").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let new_id = ensure_column(env, job.project_id, name, state_type, position)
                .await
                .map_err(|e| e.message)?;
            if let Some(old_id) = item.get("id").and_then(|v| v.as_i64()) {
                column_map.insert(old_id, new_id);
            }
            column_by_name.insert(name.to_lowercase(), new_id);
        }
    }

    if let Some(list) = payload.get("issueTypes").and_then(|v| v.as_array()) {
        for item in list {
            if let Some(name) = str_field(item, &["name"]) {
                let _ = ensure_named(env, "issue_type", job.project_id, name).await;
            }
        }
    }
    let mut label_by_name: std::collections::HashMap<String, i64> =
        std::collections::HashMap::new();
    if let Some(list) = payload.get("labels").and_then(|v| v.as_array()) {
        for item in list {
            if let Some(name) = str_field(item, &["name"]) {
                if let Ok(id) = ensure_named(env, "label", job.project_id, name).await {
                    label_by_name.insert(name.to_lowercase(), id);
                }
            }
        }
    }

    let issues = payload
        .get("issues")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let total = issues.len() as i64;
    #[derive(Deserialize)]
    struct ProgressRow {
        processed: i64,
    }
    let resume: i64 = first::<ProgressRow>(
        env,
        "SELECT processed FROM import_job WHERE id = ?",
        &[job.id.into()],
    )
    .await
    .map_err(|e| e.message)?
    .map(|r| r.processed)
    .unwrap_or(0);
    let start = if resume < 0 || resume > total {
        0
    } else {
        resume
    };
    let batch = var(env, "IMPORT_BATCH_SIZE")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(100);
    let end = (start + batch).min(total);
    let mut pending_relations: Vec<(i64, String, String)> = Vec::new();
    let mut index = start;

    for issue in &issues[start as usize..end as usize] {
        index += 1;
        let Some(title) = str_field(issue, &["title"]) else {
            continue;
        };
        let description = str_field(issue, &["description"]).unwrap_or("");
        let priority = match str_field(issue, &["priority"]) {
            Some(p @ ("none" | "low" | "medium" | "high" | "urgent")) => Some(p.to_string()),
            _ => None,
        };
        let column_id = issue
            .get("columnId")
            .and_then(|v| v.as_i64())
            .and_then(|id| column_map.get(&id).copied())
            .or_else(|| {
                str_field(issue, &["columnName", "column", "status"])
                    .and_then(|n| column_by_name.get(&n.to_lowercase()).copied())
            })
            .unwrap_or(default_column);

        #[derive(Deserialize)]
        struct SeqRow {
            seq: i64,
        }
        let seq = first::<SeqRow>(
            env,
            "UPDATE project SET next_sequence = next_sequence + 1 WHERE id = ? RETURNING next_sequence - 1 AS seq",
            &[job.project_id.into()],
        )
        .await
        .map_err(|e| e.message)?
        .map(|r| r.seq)
        .ok_or("Project not found")?;

        let issue_id = insert(
            env,
            "INSERT INTO issue (project_id, sequence_number, column_id, title, description, priority) VALUES (?, ?, ?, ?, ?, ?)",
            &[
                job.project_id.into(),
                seq.into(),
                column_id.into(),
                title.to_string().into(),
                description.to_string().into(),
                priority.into(),
            ],
        )
        .await
        .map_err(|e| e.message)?;

        if issue
            .get("archived")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let _ = run(
                env,
                "UPDATE issue SET archived_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
                &[issue_id.into()],
            )
            .await;
        }
        if let Some(labels) = issue.get("labels").and_then(|v| v.as_array()) {
            for label in labels {
                if let Some(name) = label.as_str() {
                    if let Some(label_id) = label_by_name.get(&name.to_lowercase()) {
                        let _ = run(
                            env,
                            "INSERT OR IGNORE INTO issue_label (issue_id, label_id) VALUES (?, ?)",
                            &[issue_id.into(), (*label_id).into()],
                        )
                        .await;
                    }
                }
            }
        }
        let external_id = str_field(
            issue,
            &["externalId", "external_id", "identifier", "key", "id"],
        );
        if let Some(ext) = external_id {
            let _ = run(
                env,
                "INSERT OR REPLACE INTO import_issue_ref (import_job_id, external_id, issue_id) VALUES (?, ?, ?)",
                &[job.id.into(), ext.into(), issue_id.into()],
            )
            .await;
        }
        if let Some(comments) = issue
            .get("comments")
            .or(issue.get("comments_"))
            .and_then(|v| v.as_array())
        {
            for comment in comments {
                let Some(body) = str_field(comment, &["body", "text"]) else {
                    continue;
                };
                let author = str_field(comment, &["authorName", "author", "author_name"])
                    .unwrap_or_default();
                let text = if author.trim().is_empty() {
                    body.to_string()
                } else {
                    format!("**{author}**: {body}")
                };
                let created = str_field(comment, &["createdAt", "created_at"]);
                let _ = run(
                    env,
                    "INSERT INTO issue_comment (issue_id, author_user_id, body, created_at) VALUES (?, NULL, ?, COALESCE(?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')))",
                    &[issue_id.into(), text.into(), created.into()],
                )
                .await;
            }
        }
        if let Some(attachments) = issue
            .get("attachments")
            .or(issue.get("attachments_"))
            .and_then(|v| v.as_array())
        {
            for item in attachments {
                let Some(url) = str_field(item, &["url", "downloadUrl", "download_url"]) else {
                    continue;
                };
                let Ok(bytes) = fetch_import_attachment(url).await else {
                    continue;
                };
                let name =
                    str_field(item, &["name", "title"]).unwrap_or_else(|| "attachment".into());
                let name: String = name.chars().take(200).collect();
                let content_type = str_field(item, &["contentType", "content_type", "mimeType"])
                    .unwrap_or_else(|| "application/octet-stream".into());
                let public_id = match crate::util::new_token(16) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let r2_key = format!("attachments/{}/{}", issue_id, public_id);
                let Ok(bucket) = crate::util::bucket(env) else {
                    continue;
                };
                if bucket
                    .put(r2_key.clone(), bytes.clone())
                    .execute()
                    .await
                    .is_err()
                {
                    continue;
                }
                let _ = run(
                    env,
                    "INSERT INTO attachment (public_id, issue_id, project_id, name, content_type, size, r2_key, uploaded_by_user_id) VALUES (?, ?, ?, ?, ?, ?, ?, NULL)",
                    &[
                        public_id.into(),
                        issue_id.into(),
                        job.project_id.into(),
                        name.into(),
                        content_type.into(),
                        (bytes.len() as i64).into(),
                        r2_key.into(),
                    ],
                )
                .await;
            }
        }
        let fields_value = issue
            .get("customFields")
            .or_else(|| issue.get("custom_fields"))
            .cloned();
        let mut field_pairs: Vec<(String, String)> = Vec::new();
        if let Some(value) = fields_value {
            match value {
                Value::Array(items) => {
                    for item in items {
                        if let Some(name) = str_field(&item, &["name", "field", "key"]) {
                            if let Some(field_value) = item.get("value").and_then(scalar_text) {
                                field_pairs.push((name.to_string(), field_value));
                            }
                        }
                    }
                }
                Value::Object(map) => {
                    for (name, value) in map {
                        if let Some(field_value) = scalar_text(&value) {
                            field_pairs.push((name.to_string(), field_value));
                        }
                    }
                }
                _ => {}
            }
        }
        for (name, value) in field_pairs {
            if name.trim().is_empty() {
                continue;
            }
            if let Ok(field_id) = ensure_import_custom_field(env, job.project_id, name.trim()).await
            {
                let _ = run(
                    env,
                    "INSERT OR REPLACE INTO issue_custom_value (issue_id, field_id, value) VALUES (?, ?, ?)",
                    &[issue_id.into(), field_id.into(), value.into()],
                )
                .await;
            }
        }
        if let Some(relations) = issue.get("relations").and_then(|v| v.as_array()) {
            for rel in relations {
                let kind = str_field(rel, &["kind", "type"]).unwrap_or_else(|| "relates".into());
                if let Some(identifier) = str_field(
                    rel,
                    &["identifier", "externalId", "external_id", "key", "target"],
                ) {
                    pending_relations.push((issue_id, kind.to_string(), identifier.to_string()));
                }
            }
        }
        let _ = run(
            env,
            "UPDATE import_job SET processed = ?, total = ? WHERE id = ?",
            &[index.into(), total.into(), job.id.into()],
        )
        .await;
    }

    let done = end >= total;
    if done {
        for (issue_id, raw_kind, identifier) in pending_relations {
            #[derive(Deserialize)]
            struct RefRow {
                issue_id: i64,
            }
            let target: Option<RefRow> = first(
                env,
                "SELECT issue_id FROM import_issue_ref WHERE import_job_id = ? AND external_id = ?",
                &[job.id.into(), identifier.clone().into()],
            )
            .await
            .ok()
            .flatten();
            let Some(target) = target else { continue };
            if target.issue_id == issue_id {
                continue;
            }
            let lower = raw_kind.to_lowercase();
            let (from, to, kind) = if lower.contains("blocked_by") || lower.contains("blockedby") {
                (target.issue_id, issue_id, "blocks")
            } else if lower.contains("duplicate") {
                (issue_id, target.issue_id, "duplicates")
            } else if lower.contains("block") {
                (issue_id, target.issue_id, "blocks")
            } else {
                (issue_id, target.issue_id, "relates")
            };
            let _ = run(
                env,
                "INSERT OR IGNORE INTO issue_link (issue_id, target_issue_id, kind, created_by_user_id) VALUES (?, ?, ?, NULL)",
                &[from.into(), to.into(), kind.into()],
            )
            .await;
        }
    }
    let processed = if done { total } else { end };
    Ok((processed, total, done))
}

// ---------- Agent execution (OpenAI-compatible chat completions with tools) ----------

async fn chat_event(env: &Env, message_id: i64, kind: &str, data: Value) {
    let _ = insert(
        env,
        "INSERT INTO agent_chat_event (message_id, kind, data) VALUES (?, ?, ?)",
        &[message_id.into(), kind.into(), data.to_string().into()],
    )
    .await;
}

fn llm_tools() -> Value {
    let raw = crate::handlers::runtime::mcp_tools();
    let mut out: Vec<Value> = Vec::new();
    if let Some(items) = raw.as_array() {
        for item in items {
            out.push(json!({
                "type": "function",
                "function": {
                    "name": item.get("name").cloned().unwrap_or(Value::Null),
                    "description": item.get("description").cloned().unwrap_or(Value::Null),
                    "parameters": item.get("inputSchema").cloned().unwrap_or(json!({ "type": "object", "properties": {} })),
                }
            }));
        }
    }
    json!(out)
}

async fn llm_chat(
    env: &Env,
    model: &str,
    messages: &Value,
    tools: &Value,
    message_id: i64,
) -> Result<Value, String> {
    let api_key = var(env, "AI_API_KEY").unwrap_or_default();
    if api_key.trim().is_empty() {
        return Err("AI_API_KEY is not configured".into());
    }
    let base = var(env, "AI_API_BASE")
        .unwrap_or_else(|| "https://api.openai.com/v1".into())
        .trim_end_matches('/')
        .to_string();
    let url = format!("{base}/chat/completions");
    let mut payload = json!({
        "model": model,
        "messages": messages,
        "stream": true,
    });
    if tools.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
        payload["tools"] = tools.clone();
    }
    let body = payload.to_string();
    let headers = Headers::new();
    let _ = headers.set("content-type", "application/json");
    let _ = headers.set("authorization", &format!("Bearer {}", api_key.trim()));
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(JsValue::from_str(&body)));
    let request = Request::new_with_init(&url, &init).map_err(|e| e.to_string())?;
    let mut resp = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status_code();
    if !(200..300).contains(&status) {
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Model HTTP {status}: {}",
            text.chars().take(300).collect::<String>()
        ));
    }
    let mut raw = String::new();
    let mut content = String::new();
    let mut calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut saw_sse = false;
    let mut stream = resp.stream().map_err(|e| e.to_string())?;
    let mut buffer = String::new();
    while let Some(item) = stream.next().await {
        let bytes = item.map_err(|e| e.to_string())?;
        let chunk = String::from_utf8_lossy(&bytes);
        raw.push_str(&chunk);
        buffer.push_str(&chunk);
        while let Some(pos) = buffer.find('\n') {
            let line = buffer[..pos].trim().to_string();
            buffer.drain(..=pos);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            saw_sse = true;
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            let delta = value
                .pointer("/choices/0/delta")
                .or_else(|| value.pointer("/choices/0/message"));
            let Some(delta) = delta else {
                continue;
            };
            if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
                if !text.is_empty() {
                    content.push_str(text);
                    chat_event(
                        env,
                        message_id,
                        "token",
                        json!({ "delta": text, "content": content }),
                    )
                    .await;
                }
            }
            if let Some(items) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                for tc in items {
                    let idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    let entry = calls
                        .entry(idx)
                        .or_insert_with(|| (String::new(), String::new(), String::new()));
                    if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                        if !id.is_empty() {
                            entry.0 = id.to_string();
                        }
                    }
                    if let Some(func) = tc.get("function") {
                        if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                            if !name.is_empty() {
                                entry.1.push_str(name);
                            }
                        }
                        if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                            entry.2.push_str(args);
                        }
                    }
                }
            }
        }
    }
    if !saw_sse {
        if let Ok(value) = serde_json::from_str::<Value>(&raw) {
            if let Some(message) = value.pointer("/choices/0/message") {
                return Ok(message.clone());
            }
        }
    }
    let mut message = json!({ "role": "assistant", "content": content });
    if !calls.is_empty() {
        let items: Vec<Value> = calls
            .into_iter()
            .map(|(idx, (id, name, args))| {
                json!({
                    "id": if id.is_empty() { format!("call_{idx}") } else { id },
                    "type": "function",
                    "function": { "name": name, "arguments": args }
                })
            })
            .collect();
        message["tool_calls"] = json!(items);
    }
    Ok(message)
}

async fn chat_canceled(env: &Env, message_id: i64) -> bool {
    #[derive(Deserialize)]
    struct Row {
        status: String,
    }
    first::<Row>(
        env,
        "SELECT status FROM agent_chat_message WHERE id = ?",
        &[message_id.into()],
    )
    .await
    .ok()
    .flatten()
    .map(|r| r.status == "canceled")
    .unwrap_or(false)
}

async fn chat_actor(env: &Env, user_id: Option<&str>, project_id: Option<i64>) -> Option<AuthUser> {
    #[derive(Deserialize)]
    struct Row {
        id: String,
        name: String,
        email: String,
        username: Option<String>,
        role: String,
        email_verified: i64,
    }
    let mut row: Option<Row> = None;
    if let Some(uid) = user_id {
        row = first(
            env,
            "SELECT id, name, email, username, role, email_verified FROM \"user\" WHERE id = ?",
            &[uid.into()],
        )
        .await
        .ok()
        .flatten();
    }
    if row.is_none() {
        if let Some(pid) = project_id {
            row = first(
                env,
                "SELECT u.id, u.name, u.email, u.username, u.role, u.email_verified FROM project_member pm JOIN \"user\" u ON u.id = pm.user_id WHERE pm.project_id = ? AND pm.role = 'owner' ORDER BY u.id LIMIT 1",
                &[pid.into()],
            )
            .await
            .ok()
            .flatten();
            if row.is_none() {
                row = first(
                    env,
                    "SELECT u.id, u.name, u.email, u.username, u.role, u.email_verified FROM project p JOIN team t ON t.id = p.team_id JOIN workspace_manager wm ON wm.workspace_id = t.workspace_id JOIN \"user\" u ON u.id = wm.user_id WHERE p.id = ? AND wm.role = 'owner' ORDER BY u.id LIMIT 1",
                    &[pid.into()],
                )
                .await
                .ok()
                .flatten();
            }
        }
    }
    if row.is_none() {
        row = first(
            env,
            "SELECT id, name, email, username, role, email_verified FROM \"user\" WHERE role = 'god' ORDER BY id LIMIT 1",
            &[],
        )
        .await
        .ok()
        .flatten();
    }
    row.map(|r| AuthUser {
        id: r.id,
        name: r.name,
        email: r.email,
        username: r.username,
        role: r.role,
        email_verified: r.email_verified != 0,
    })
}

#[derive(Deserialize)]
struct ChatJobRow {
    id: i64,
    agent_id: i64,
    project_id: Option<i64>,
    user_id: Option<String>,
    content: String,
    name: String,
    instructions: String,
    model: String,
}

#[derive(Deserialize)]
struct HistoryRow {
    role: String,
    content: String,
}

#[derive(Deserialize)]
struct ProjectRow {
    key: String,
    name: String,
}

async fn process_agent_chats(env: &Env) -> Result<(), crate::error::ApiError> {
    if var(env, "AI_API_KEY")
        .map(|k| k.trim().is_empty())
        .unwrap_or(true)
    {
        return Ok(());
    }
    let jobs: Vec<ChatJobRow> = all(
        env,
        "SELECT m.id, m.agent_id, m.project_id, m.user_id, m.content, a.name, a.instructions, a.model FROM agent_chat_message m JOIN agent a ON a.id = m.agent_id JOIN project p ON p.id = m.project_id WHERE m.status = 'queued' AND m.role IN ('user', 'system') AND a.enabled = 1 AND p.archived_at IS NULL ORDER BY m.id LIMIT 5",
        &[],
    )
    .await?;
    let tools = llm_tools();
    for job in jobs {
        run(
            env,
            "UPDATE agent_chat_message SET status = 'running' WHERE id = ?",
            &[job.id.into()],
        )
        .await?;
        chat_event(env, job.id, "status", json!({ "status": "running" })).await;
        let history: Vec<HistoryRow> = all(
            env,
            "SELECT role, content FROM agent_chat_message WHERE agent_id = ? AND COALESCE(project_id, -1) = ? AND id < ? AND status IN ('done', 'failed') AND role IN ('user', 'assistant') ORDER BY id DESC LIMIT 20",
            &[
                job.agent_id.into(),
                job.project_id.unwrap_or(-1).into(),
                job.id.into(),
            ],
        )
        .await?;
        let project: Option<ProjectRow> = match job.project_id {
            Some(pid) => {
                first(
                    env,
                    "SELECT key, name FROM project WHERE id = ?",
                    &[pid.into()],
                )
                .await?
            }
            None => None,
        };
        let project_hint = project
            .map(|p| format!("\n\nCurrent project: {} (key {}).", p.name, p.key))
            .unwrap_or_default();
        let system = format!(
            "You are {}, an AI agent in the It's a Plan project tracker. Use the provided tools to read and change project data when needed. Answer concisely and accurately in Markdown.\n\n{}{}",
            job.name, job.instructions, project_hint
        );
        let mut messages: Vec<Value> = Vec::new();
        messages.push(json!({ "role": "system", "content": system }));
        for item in history.into_iter().rev() {
            messages.push(json!({ "role": item.role, "content": item.content }));
        }
        messages.push(json!({ "role": "user", "content": job.content }));
        let model = if job.model.trim().is_empty() {
            var(env, "AI_MODEL").unwrap_or_else(|| "gpt-4o-mini".into())
        } else {
            job.model.clone()
        };
        let actor = chat_actor(env, job.user_id.as_deref(), job.project_id).await;
        let mut final_content: Option<String> = None;
        let mut failure: Option<String> = None;
        let mut canceled = false;
        for _ in 0..6 {
            if chat_canceled(env, job.id).await {
                canceled = true;
                break;
            }
            let message = match llm_chat(env, &model, &json!(messages), &tools, job.id).await {
                Ok(m) => m,
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            };
            if chat_canceled(env, job.id).await {
                canceled = true;
                break;
            }
            let content = message
                .get("content")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if !content.is_empty() {
                chat_event(env, job.id, "assistant", json!({ "content": content })).await;
            }
            let tool_calls = message
                .get("tool_calls")
                .and_then(|t| t.as_array())
                .cloned()
                .unwrap_or_default();
            if tool_calls.is_empty() {
                final_content = Some(content);
                break;
            }
            messages.push(message.clone());
            for call in tool_calls {
                let call_id = call
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = call
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let raw_args = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}");
                let args: Value = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
                chat_event(
                    env,
                    job.id,
                    "tool_call",
                    json!({ "id": call_id, "name": name, "arguments": args }),
                )
                .await;
                let result = match &actor {
                    Some(user) => {
                        match crate::handlers::runtime::mcp_tool(env, user, &name, &args).await {
                            Ok(value) => json!({ "ok": true, "result": value }),
                            Err(err) => json!({ "ok": false, "error": err.message }),
                        }
                    }
                    None => {
                        json!({ "ok": false, "error": "No actor user is available for tool calls" })
                    }
                };
                chat_event(
                    env,
                    job.id,
                    "tool_result",
                    json!({ "toolCallId": call_id, "name": name, "result": result }),
                )
                .await;
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": result.to_string(),
                }));
            }
        }
        if canceled {
            run(
                env,
                "UPDATE agent_chat_message SET status = 'canceled' WHERE id = ?",
                &[job.id.into()],
            )
            .await?;
            chat_event(env, job.id, "status", json!({ "status": "canceled" })).await;
            continue;
        }
        if failure.is_none() && final_content.is_none() {
            failure = Some("The agent stopped after too many tool steps".into());
        }
        match (failure, final_content) {
            (None, Some(reply)) => {
                let assistant_id = insert(
                    env,
                    "INSERT INTO agent_chat_message (agent_id, project_id, role, content, status, reply_to_id) VALUES (?, ?, 'assistant', ?, 'done', ?)",
                    &[
                        job.agent_id.into(),
                        job.project_id.into(),
                        reply.clone().into(),
                        job.id.into(),
                    ],
                )
                .await?;
                run(
                    env,
                    "UPDATE agent_chat_message SET status = 'done' WHERE id = ?",
                    &[job.id.into()],
                )
                .await?;
                chat_event(
                    env,
                    job.id,
                    "result",
                    json!({ "messageId": assistant_id, "content": reply }),
                )
                .await;
            }
            (error, _) => {
                let error = error.unwrap_or_else(|| "Empty model response".into());
                run(
                    env,
                    "UPDATE agent_chat_message SET status = 'failed' WHERE id = ?",
                    &[job.id.into()],
                )
                .await?;
                chat_event(env, job.id, "error", json!({ "error": error })).await;
            }
        }
    }
    Ok(())
}
