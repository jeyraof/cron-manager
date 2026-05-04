use std::path::Path;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Local, SecondsFormat};
use uuid::Uuid;

use crate::db::{Database, JobRecord};
use crate::util;

pub const APPLE_NOT_ON_BATTERY: &str = "@AppleNotOnBattery";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrontabLine {
    Blank(String),
    Comment(String),
    Env(String),
    Invalid(String),
    Job(JobLine),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobLine {
    pub schedule: String,
    pub command: String,
    pub apple_not_on_battery: bool,
}

#[derive(Clone, Debug)]
pub struct NextRun {
    pub display: String,
    pub epoch: i64,
}

pub fn parse_crontab(input: &str) -> Vec<CrontabLine> {
    input.lines().map(parse_line).collect()
}

pub fn parse_line(raw: &str) -> CrontabLine {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return CrontabLine::Blank(raw.to_string());
    }
    if trimmed.starts_with('#') {
        return CrontabLine::Comment(raw.to_string());
    }
    if is_env_line(trimmed) {
        return CrontabLine::Env(raw.to_string());
    }
    match parse_job(trimmed) {
        Some(job) => CrontabLine::Job(job),
        None => CrontabLine::Invalid(raw.to_string()),
    }
}

pub fn render_crontab(lines: &[CrontabLine]) -> String {
    let mut output = String::new();
    for line in lines {
        match line {
            CrontabLine::Blank(raw)
            | CrontabLine::Comment(raw)
            | CrontabLine::Env(raw)
            | CrontabLine::Invalid(raw) => output.push_str(raw),
            CrontabLine::Job(job) => output.push_str(&render_job(job)),
        }
        output.push('\n');
    }
    output
}

pub fn render_job(job: &JobLine) -> String {
    if job.apple_not_on_battery {
        format!("{} {} {}", job.schedule, APPLE_NOT_ON_BATTERY, job.command)
    } else {
        format!("{} {}", job.schedule, job.command)
    }
}

pub fn wrap_jobs_for_apply(
    lines: Vec<CrontabLine>,
    db: &Database,
    exe_path: &Path,
) -> Result<Vec<CrontabLine>> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        match line {
            CrontabLine::Job(mut job) => {
                if let Some(id) = extract_wrapped_job_id(&job.command) {
                    if let Some(record) = db.get_job(&id)? {
                        let updated = JobRecord {
                            schedule: job.schedule.clone(),
                            ..record
                        };
                        db.upsert_job(&updated)?;
                    } else {
                        let record = JobRecord {
                            id: id.clone(),
                            label: format!("managed {id}"),
                            schedule: job.schedule.clone(),
                            command: job.command.clone(),
                            wrapped_command: job.command.clone(),
                        };
                        db.upsert_job(&record)?;
                    }
                    out.push(CrontabLine::Job(job));
                    continue;
                }

                prepare_new_managed_job(&mut job, db, exe_path, None)?;
                out.push(CrontabLine::Job(job));
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

pub fn prepare_new_managed_job(
    job: &mut JobLine,
    db: &Database,
    exe_path: &Path,
    label: Option<String>,
) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    let original = job.command.clone();
    let wrapped = build_wrapped_command(exe_path, &id, &original);
    let record = JobRecord {
        id: id.clone(),
        label: label.unwrap_or_else(|| util::first_words(&original, 4, 48)),
        schedule: job.schedule.clone(),
        command: original,
        wrapped_command: wrapped.clone(),
    };
    db.upsert_job(&record)?;
    job.command = wrapped;
    Ok(id)
}

pub fn build_wrapped_command(exe_path: &Path, id: &str, command: &str) -> String {
    let encoded = STANDARD.encode(command.as_bytes());
    format!(
        "{} __run --id {} --cmd-b64 {}",
        util::shell_quote(&exe_path.display().to_string()),
        util::shell_quote(id),
        util::shell_quote(&encoded)
    )
}

pub fn extract_wrapped_job_id(command: &str) -> Option<String> {
    let words = shell_words::split(command).ok()?;
    let run_pos = words.iter().position(|word| word == "__run")?;
    let mut i = run_pos + 1;
    while i + 1 < words.len() {
        if words[i] == "--id" {
            return Some(words[i + 1].clone());
        }
        i += 1;
    }
    None
}

pub fn normalize_alias(schedule: &str) -> Option<&'static str> {
    match schedule {
        "@yearly" | "@annually" => Some("0 0 1 1 *"),
        "@monthly" => Some("0 0 1 * *"),
        "@weekly" => Some("0 0 * * 0"),
        "@daily" | "@midnight" => Some("0 0 * * *"),
        "@hourly" => Some("0 * * * *"),
        _ => None,
    }
}

pub fn expression_for_next(schedule: &str) -> Option<String> {
    if schedule == "@reboot" {
        return None;
    }
    if let Some(alias) = normalize_alias(schedule) {
        return Some(alias.to_string());
    }
    Some(schedule.to_string())
}

pub fn next_run(schedule: &str, timezone: &str) -> Result<Option<NextRun>> {
    let Some(expr) = expression_for_next(schedule) else {
        return Ok(None);
    };
    let cron = cronexpr::parse_crontab(&format!("{expr} {timezone}"))
        .with_context(|| format!("invalid cron schedule: {schedule}"))?;
    let now = Local::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let next = cron.find_next(now.as_str())?;
    let next_text = next.to_string();
    let rfc3339 = next_text.split('[').next().unwrap_or(&next_text);
    let fixed = DateTime::parse_from_rfc3339(rfc3339)
        .with_context(|| format!("failed to parse next timestamp: {next_text}"))?;
    let local = fixed.with_timezone(&Local);
    Ok(Some(NextRun {
        display: local.format("%Y-%m-%d %H:%M:%S").to_string(),
        epoch: local.timestamp(),
    }))
}

pub fn describe_schedule(schedule: &str) -> String {
    match schedule {
        "@reboot" => "on reboot".to_string(),
        "@hourly" => "hourly".to_string(),
        "@daily" | "@midnight" => "daily at 00:00".to_string(),
        "@weekly" => "weekly on Sunday at 00:00".to_string(),
        "@monthly" => "monthly on day 1 at 00:00".to_string(),
        "@yearly" | "@annually" => "yearly on Jan 1 at 00:00".to_string(),
        _ => schedule.to_string(),
    }
}

pub fn validate_schedule(schedule: &str, timezone: &str) -> Result<()> {
    if schedule == "@reboot" {
        return Ok(());
    }
    let Some(expr) = expression_for_next(schedule) else {
        return Ok(());
    };
    cronexpr::parse_crontab(&format!("{expr} {timezone}"))
        .with_context(|| format!("invalid cron schedule: {schedule}"))?;
    Ok(())
}

pub fn jobs(lines: &[CrontabLine]) -> impl Iterator<Item = (usize, &JobLine)> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| match line {
            CrontabLine::Job(job) => Some((idx, job)),
            _ => None,
        })
}

fn is_env_line(trimmed: &str) -> bool {
    let Some(eq) = trimmed.find('=') else {
        return false;
    };
    let lhs = trimmed[..eq].trim();
    !lhs.is_empty()
        && lhs
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn parse_job(trimmed: &str) -> Option<JobLine> {
    if trimmed.starts_with('@') {
        let (schedule, rest) = split_first_token(trimmed)?;
        if !is_special_schedule(schedule) {
            return None;
        }
        let command = rest.trim_start();
        if command.is_empty() {
            return None;
        }
        let (apple_not_on_battery, command) = peel_apple_not_on_battery(command);
        return Some(JobLine {
            schedule: schedule.to_string(),
            command: command.to_string(),
            apple_not_on_battery,
        });
    }

    let (fields, rest) = split_n_tokens(trimmed, 5)?;
    if rest.trim().is_empty() {
        return None;
    }
    let (apple_not_on_battery, command) = peel_apple_not_on_battery(rest.trim_start());
    Some(JobLine {
        schedule: fields.join(" "),
        command: command.to_string(),
        apple_not_on_battery,
    })
}

fn is_special_schedule(value: &str) -> bool {
    matches!(
        value,
        "@reboot"
            | "@yearly"
            | "@annually"
            | "@monthly"
            | "@weekly"
            | "@daily"
            | "@midnight"
            | "@hourly"
    )
}

fn split_first_token(input: &str) -> Option<(&str, &str)> {
    let mut end = None;
    for (idx, ch) in input.char_indices() {
        if ch.is_whitespace() {
            end = Some(idx);
            break;
        }
    }
    let end = end?;
    Some((&input[..end], &input[end..]))
}

fn split_n_tokens(input: &str, count: usize) -> Option<(Vec<String>, &str)> {
    let mut fields = Vec::with_capacity(count);
    let mut pos = 0;
    for _ in 0..count {
        while pos < input.len() {
            let ch = input[pos..].chars().next()?;
            if !ch.is_whitespace() {
                break;
            }
            pos += ch.len_utf8();
        }
        let start = pos;
        while pos < input.len() {
            let ch = input[pos..].chars().next()?;
            if ch.is_whitespace() {
                break;
            }
            pos += ch.len_utf8();
        }
        if start == pos {
            return None;
        }
        fields.push(input[start..pos].to_string());
    }
    Some((fields, &input[pos..]))
}

fn peel_apple_not_on_battery(command: &str) -> (bool, &str) {
    let trimmed = command.trim_start();
    if let Some(rest) = trimmed.strip_prefix(APPLE_NOT_ON_BATTERY)
        && rest.starts_with(char::is_whitespace)
    {
        return (true, rest.trim_start());
    }
    (false, command)
}

pub fn ensure_valid_job(job: &JobLine) -> Result<()> {
    if job.command.trim().is_empty() {
        bail!("command must not be empty");
    }
    if job.schedule.trim().is_empty() {
        bail!("schedule must not be empty");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_env_comments_and_jobs() {
        let lines = parse_crontab(
            "MAILTO = me@example.com\n# hi\n\n*/5 * * * * @AppleNotOnBattery echo ok\n@daily echo day\n",
        );
        assert!(matches!(lines[0], CrontabLine::Env(_)));
        assert!(matches!(lines[1], CrontabLine::Comment(_)));
        assert!(matches!(lines[2], CrontabLine::Blank(_)));
        let CrontabLine::Job(job) = &lines[3] else {
            panic!("expected job");
        };
        assert_eq!(job.schedule, "*/5 * * * *");
        assert_eq!(job.command, "echo ok");
        assert!(job.apple_not_on_battery);
    }

    #[test]
    fn extracts_wrapped_id() {
        let cmd = "'/usr/local/bin/cron-manager' __run --id 'abc' --cmd-b64 'ZWNo bw=='";
        assert_eq!(extract_wrapped_job_id(cmd).as_deref(), Some("abc"));
    }
}
