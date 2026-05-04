use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Local};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::prelude::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};

use crate::context::TargetUser;
use crate::crontab::{self, JobLine};
use crate::db::{Database, RunRecord};
use crate::spool;
use crate::util;

#[derive(Clone, Debug)]
struct StatusJob {
    id: Option<String>,
    label: String,
    schedule: String,
    command: String,
    next: Option<crontab::NextRun>,
    last: Option<RunRecord>,
    parse_error: Option<String>,
}

pub fn run_status(target: &TargetUser) -> Result<()> {
    if !io::stdout().is_terminal() {
        let jobs = load_status_jobs(target)?;
        print_static_status(target, &jobs);
        return Ok(());
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let result = run_status_loop(target, &mut terminal);
    disable_raw_mode().ok();
    execute!(terminal.backend_mut(), LeaveAlternateScreen).ok();
    terminal.show_cursor().ok();
    result
}

fn run_status_loop(
    target: &TargetUser,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
) -> Result<()> {
    let mut jobs = load_status_jobs(target).unwrap_or_default();
    let mut error = None::<String>;
    let mut selected = 0_usize;
    let mut last_refresh = Instant::now() - Duration::from_secs(10);

    loop {
        if last_refresh.elapsed() >= Duration::from_secs(1) {
            match load_status_jobs(target) {
                Ok(new_jobs) => {
                    jobs = new_jobs;
                    if selected >= jobs.len() {
                        selected = jobs.len().saturating_sub(1);
                    }
                    error = None;
                }
                Err(err) => error = Some(err.to_string()),
            }
            last_refresh = Instant::now();
        }

        terminal.draw(|frame| {
            let area = frame.area();
            let vertical = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Min(8),
                    Constraint::Length(8),
                ])
                .split(area);

            let title = format!(
                "cron-manager status | target={} | q/Esc: quit | r: refresh",
                target.name
            );
            frame.render_widget(
                Paragraph::new(error.clone().unwrap_or(title))
                    .block(Block::default().borders(Borders::ALL).title("Status")),
                vertical[0],
            );

            let rows = jobs.iter().enumerate().map(|(idx, job)| {
                let style = if idx == selected {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::White)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                Row::new(vec![
                    Cell::from(job.label.clone()),
                    Cell::from(job.schedule.clone()),
                    Cell::from(last_status(job.last.as_ref())),
                    Cell::from(next_display(job)),
                    Cell::from(remaining_display(job.next.as_ref())),
                ])
                .style(style)
            });

            let table = Table::new(
                rows,
                [
                    Constraint::Percentage(24),
                    Constraint::Percentage(18),
                    Constraint::Percentage(14),
                    Constraint::Percentage(26),
                    Constraint::Percentage(18),
                ],
            )
            .header(
                Row::new(["Job", "Schedule", "Last", "Next", "Remaining"]).style(
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
            )
            .block(Block::default().borders(Borders::ALL).title("Jobs"));
            frame.render_widget(table, vertical[1]);

            let detail = jobs
                .get(selected)
                .map(detail_text)
                .unwrap_or_else(|| "No cron jobs found.".to_string());
            frame.render_widget(
                Paragraph::new(detail)
                    .wrap(Wrap { trim: false })
                    .block(Block::default().borders(Borders::ALL).title("Details")),
                vertical[2],
            );
        })?;

        if event::poll(Duration::from_millis(250))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Char('r') => last_refresh = Instant::now() - Duration::from_secs(10),
                KeyCode::Up => selected = selected.saturating_sub(1),
                KeyCode::Down if selected + 1 < jobs.len() => {
                    selected += 1;
                }
                _ => {}
            }
        }
    }

    Ok(())
}

fn load_status_jobs(target: &TargetUser) -> Result<Vec<StatusJob>> {
    let timezone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string());
    let lines = spool::read_lines(target)?;
    let db = Database::open_for_target(target).ok();
    let mut jobs = Vec::new();
    for (_, line) in crontab::jobs(&lines) {
        jobs.push(status_job_from_line(line, db.as_ref(), &timezone));
    }
    Ok(jobs)
}

fn status_job_from_line(line: &JobLine, db: Option<&Database>, timezone: &str) -> StatusJob {
    let id = crontab::extract_wrapped_job_id(&line.command);
    let record = id
        .as_deref()
        .and_then(|id| db.and_then(|db| db.get_job(id).ok().flatten()));
    let last = id
        .as_deref()
        .and_then(|id| db.and_then(|db| db.last_run(id).ok().flatten()));
    let (label, command) = if let Some(record) = record {
        (record.label, record.command)
    } else {
        (
            util::first_words(&line.command, 4, 48),
            line.command.clone(),
        )
    };
    let (next, parse_error) = match crontab::next_run(&line.schedule, timezone) {
        Ok(next) => (next, None),
        Err(err) => (None, Some(err.to_string())),
    };
    StatusJob {
        id,
        label,
        schedule: line.schedule.clone(),
        command,
        next,
        last,
        parse_error,
    }
}

fn last_status(run: Option<&RunRecord>) -> String {
    match run {
        Some(run) if run.success => format!("ok {}", format_time(run.finished_at)),
        Some(run) => format!(
            "fail {}",
            run.exit_code.map_or("?".to_string(), |v| v.to_string())
        ),
        None => "never".to_string(),
    }
}

fn next_display(job: &StatusJob) -> String {
    if let Some(err) = &job.parse_error {
        return format!("invalid: {err}");
    }
    job.next
        .as_ref()
        .map(|next| next.display.clone())
        .unwrap_or_else(|| "on reboot".to_string())
}

fn remaining_display(next: Option<&crontab::NextRun>) -> String {
    let Some(next) = next else {
        return "-".to_string();
    };
    let secs = next.epoch - Local::now().timestamp();
    if secs <= 0 {
        return "due".to_string();
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let minutes = (secs % 3_600) / 60;
    let seconds = secs % 60;
    if days > 0 {
        format!("{days}d {hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    }
}

fn detail_text(job: &StatusJob) -> String {
    let mut text = String::new();
    text.push_str(&format!(
        "id: {}\n",
        job.id.as_deref().unwrap_or("(unmanaged)")
    ));
    text.push_str(&format!(
        "schedule: {} ({})\n",
        job.schedule,
        crontab::describe_schedule(&job.schedule)
    ));
    text.push_str(&format!("command: {}\n", job.command));
    if let Some(run) = &job.last {
        text.push_str(&format!(
            "last: {} exit={:?} duration={}ms\n",
            if run.success { "success" } else { "failure" },
            run.exit_code,
            run.duration_ms
        ));
        if !run.stderr_tail.trim().is_empty() {
            text.push_str("stderr tail:\n");
            text.push_str(&run.stderr_tail);
        } else if !run.stdout_tail.trim().is_empty() {
            text.push_str("stdout tail:\n");
            text.push_str(&run.stdout_tail);
        }
    }
    text
}

fn format_time(epoch: i64) -> String {
    DateTime::from_timestamp(epoch, 0)
        .map(|dt| dt.with_timezone(&Local).format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "?".to_string())
}

fn print_static_status(target: &TargetUser, jobs: &[StatusJob]) {
    println!("cron-manager status target={}", target.name);
    for job in jobs {
        println!(
            "{} | {} | last={} | next={} | remaining={}",
            job.label,
            job.schedule,
            last_status(job.last.as_ref()),
            next_display(job),
            remaining_display(job.next.as_ref())
        );
    }
}
