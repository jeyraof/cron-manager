use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use chrono::{DateTime, Local};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::prelude::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};
use ratatui::{Frame, Terminal};

use crate::context::TargetUser;
use crate::crontab::{self, CrontabLine, JobLine};
use crate::db::{Database, RunRecord};
use crate::spool;
use crate::util;

#[derive(Clone, Debug)]
struct StatusJob {
    line_idx: usize,
    raw: JobLine,
    id: Option<String>,
    label: String,
    schedule: String,
    command: String,
    next: Option<crontab::NextRun>,
    last: Option<RunRecord>,
    parse_error: Option<String>,
}

#[derive(Clone, Debug)]
enum Screen {
    Browse,
    Add(AddForm),
    ConfirmDelete(StatusJob),
}

#[derive(Clone, Debug)]
enum PostAction {
    None,
    Quit,
    ForceRefresh,
    StartAdd,
    StartDelete(StatusJob),
    ApplyAdd(AddForm),
    ApplyDelete(StatusJob),
    Cancelled,
    SelectUp,
    SelectDown,
}

#[derive(Clone, Debug)]
struct AddForm {
    timezone: String,
    step: AddStep,
    input: String,
    error: Option<String>,
    label: Option<String>,
    schedule: Option<String>,
    command: Option<String>,
    weekdays: Option<String>,
    month: Option<usize>,
    day: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddStep {
    Label,
    ScheduleKind,
    EveryMinutes,
    EveryHours,
    DailyTime,
    WeekdaysTime,
    SelectedWeekdaysDays,
    SelectedWeekdaysTime,
    MonthlyDay,
    MonthlyTime,
    YearlyMonth,
    YearlyDay,
    YearlyTime,
    AdvancedExpression,
    Command,
    Confirm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddFormAction {
    None,
    Apply,
    Cancel,
}

impl AddForm {
    fn new(timezone: String) -> Self {
        Self {
            timezone,
            step: AddStep::Label,
            input: String::new(),
            error: None,
            label: None,
            schedule: None,
            command: None,
            weekdays: None,
            month: None,
            day: None,
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> AddFormAction {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('u') {
                self.input.clear();
            }
            return AddFormAction::None;
        }

        if self.step == AddStep::Confirm {
            return match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => AddFormAction::Apply,
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => AddFormAction::Cancel,
                _ => AddFormAction::None,
            };
        }

        match key.code {
            KeyCode::Esc => AddFormAction::Cancel,
            KeyCode::Enter => {
                self.submit_current();
                AddFormAction::None
            }
            KeyCode::Backspace => {
                self.input.pop();
                AddFormAction::None
            }
            KeyCode::Char(ch) => {
                self.input.push(ch);
                AddFormAction::None
            }
            _ => AddFormAction::None,
        }
    }

    fn submit_current(&mut self) {
        self.error = None;
        let input = self.input.trim().to_string();
        let result: Result<()> = (|| match self.step {
            AddStep::Label => {
                self.label = if input.is_empty() { None } else { Some(input) };
                self.step = AddStep::ScheduleKind;
                Ok(())
            }
            AddStep::ScheduleKind => self.submit_schedule_kind(&input),
            AddStep::EveryMinutes => {
                let n = parse_usize(&input, "minutes", 1, 59)?;
                self.set_schedule(format!("*/{n} * * * *"))
            }
            AddStep::EveryHours => {
                let n = parse_usize(&input, "hours", 1, 23)?;
                self.set_schedule(format!("0 */{n} * * *"))
            }
            AddStep::DailyTime => {
                let (hour, minute) = parse_hhmm(&input)?;
                self.set_schedule(format!("{minute} {hour} * * *"))
            }
            AddStep::WeekdaysTime => {
                let (hour, minute) = parse_hhmm(&input)?;
                self.set_schedule(format!("{minute} {hour} * * 1-5"))
            }
            AddStep::SelectedWeekdaysDays => {
                self.weekdays = Some(parse_weekdays(&input)?);
                self.step = AddStep::SelectedWeekdaysTime;
                Ok(())
            }
            AddStep::SelectedWeekdaysTime => {
                let days = self
                    .weekdays
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("weekdays are missing"))?;
                let (hour, minute) = parse_hhmm(&input)?;
                self.set_schedule(format!("{minute} {hour} * * {days}"))
            }
            AddStep::MonthlyDay => {
                self.day = Some(parse_usize(&input, "day of month", 1, 31)?);
                self.step = AddStep::MonthlyTime;
                Ok(())
            }
            AddStep::MonthlyTime => {
                let day = self
                    .day
                    .ok_or_else(|| anyhow::anyhow!("day of month is missing"))?;
                let (hour, minute) = parse_hhmm(&input)?;
                self.set_schedule(format!("{minute} {hour} {day} * *"))
            }
            AddStep::YearlyMonth => {
                self.month = Some(parse_usize(&input, "month", 1, 12)?);
                self.step = AddStep::YearlyDay;
                Ok(())
            }
            AddStep::YearlyDay => {
                self.day = Some(parse_usize(&input, "day of month", 1, 31)?);
                self.step = AddStep::YearlyTime;
                Ok(())
            }
            AddStep::YearlyTime => {
                let month = self
                    .month
                    .ok_or_else(|| anyhow::anyhow!("month is missing"))?;
                let day = self
                    .day
                    .ok_or_else(|| anyhow::anyhow!("day of month is missing"))?;
                let (hour, minute) = parse_hhmm(&input)?;
                self.set_schedule(format!("{minute} {hour} {day} {month} *"))
            }
            AddStep::AdvancedExpression => {
                if input.is_empty() {
                    bail!("cron expression is required");
                }
                self.set_schedule(input)
            }
            AddStep::Command => {
                util::validate_nonempty(&input, "command")?;
                self.command = Some(input);
                self.step = AddStep::Confirm;
                Ok(())
            }
            AddStep::Confirm => Ok(()),
        })();

        match result {
            Ok(()) => self.input.clear(),
            Err(err) => self.error = Some(err.to_string()),
        }
    }

    fn submit_schedule_kind(&mut self, input: &str) -> Result<()> {
        match parse_usize(input, "schedule type", 1, 9)? {
            1 => self.step = AddStep::EveryMinutes,
            2 => self.step = AddStep::EveryHours,
            3 => self.step = AddStep::DailyTime,
            4 => self.step = AddStep::WeekdaysTime,
            5 => self.step = AddStep::SelectedWeekdaysDays,
            6 => self.step = AddStep::MonthlyDay,
            7 => self.step = AddStep::YearlyMonth,
            8 => self.set_schedule("@reboot".to_string())?,
            9 => self.step = AddStep::AdvancedExpression,
            _ => unreachable!(),
        }
        Ok(())
    }

    fn set_schedule(&mut self, schedule: String) -> Result<()> {
        crontab::validate_schedule(&schedule, &self.timezone)?;
        self.schedule = Some(schedule);
        self.step = AddStep::Command;
        Ok(())
    }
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
    let timezone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string());
    let mut jobs = load_status_jobs(target).unwrap_or_default();
    let mut load_error = None::<String>;
    let mut message = None::<String>;
    let mut selected = 0_usize;
    let mut last_refresh = Instant::now() - Duration::from_secs(10);
    let mut screen = Screen::Browse;

    loop {
        if matches!(screen, Screen::Browse) && last_refresh.elapsed() >= Duration::from_secs(1) {
            match load_status_jobs(target) {
                Ok(new_jobs) => {
                    jobs = new_jobs;
                    if selected >= jobs.len() {
                        selected = jobs.len().saturating_sub(1);
                    }
                    load_error = None;
                }
                Err(err) => load_error = Some(err.to_string()),
            }
            last_refresh = Instant::now();
        }

        terminal.draw(|frame| match &screen {
            Screen::Browse => render_browse(frame, target, &jobs, selected, &message, &load_error),
            Screen::Add(form) => render_add_form(frame, target, form),
            Screen::ConfirmDelete(job) => render_delete_confirm(frame, target, job),
        })?;

        if event::poll(Duration::from_millis(250))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            let action = match &mut screen {
                Screen::Browse => handle_browse_key(key, &jobs, selected, &mut message),
                Screen::Add(form) => match form.handle_key(key) {
                    AddFormAction::None => PostAction::None,
                    AddFormAction::Apply => PostAction::ApplyAdd(form.clone()),
                    AddFormAction::Cancel => PostAction::Cancelled,
                },
                Screen::ConfirmDelete(job) => match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => PostAction::ApplyDelete(job.clone()),
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => PostAction::Cancelled,
                    _ => PostAction::None,
                },
            };

            match action {
                PostAction::None => {}
                PostAction::Quit => break,
                PostAction::ForceRefresh => {
                    message = None;
                    last_refresh = Instant::now() - Duration::from_secs(10);
                }
                PostAction::StartAdd => {
                    message = None;
                    screen = Screen::Add(AddForm::new(timezone.clone()));
                }
                PostAction::StartDelete(job) => {
                    message = None;
                    screen = Screen::ConfirmDelete(job);
                }
                PostAction::ApplyAdd(form) => {
                    match apply_add_job(target, &form) {
                        Ok(label) => message = Some(format!("Added: {label}")),
                        Err(err) => message = Some(format!("Add failed: {err}")),
                    }
                    screen = Screen::Browse;
                    last_refresh = Instant::now() - Duration::from_secs(10);
                }
                PostAction::ApplyDelete(job) => {
                    match apply_delete_job(target, &job) {
                        Ok(label) => message = Some(format!("Removed: {label}")),
                        Err(err) => message = Some(format!("Delete failed: {err}")),
                    }
                    screen = Screen::Browse;
                    last_refresh = Instant::now() - Duration::from_secs(10);
                }
                PostAction::Cancelled => {
                    message = Some("Cancelled.".to_string());
                    screen = Screen::Browse;
                }
                PostAction::SelectUp => selected = selected.saturating_sub(1),
                PostAction::SelectDown if selected + 1 < jobs.len() => selected += 1,
                PostAction::SelectDown => {}
            }
        }
    }

    Ok(())
}

fn handle_browse_key(
    key: KeyEvent,
    jobs: &[StatusJob],
    selected: usize,
    message: &mut Option<String>,
) -> PostAction {
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => PostAction::Quit,
        KeyCode::Char('r') => PostAction::ForceRefresh,
        KeyCode::Char('a') => PostAction::StartAdd,
        KeyCode::Char('d') => match jobs.get(selected).cloned() {
            Some(job) => PostAction::StartDelete(job),
            None => {
                *message = Some("No cron jobs found.".to_string());
                PostAction::None
            }
        },
        KeyCode::Up => PostAction::SelectUp,
        KeyCode::Down => PostAction::SelectDown,
        _ => PostAction::None,
    }
}

fn render_browse(
    frame: &mut Frame<'_>,
    target: &TargetUser,
    jobs: &[StatusJob],
    selected: usize,
    message: &Option<String>,
    load_error: &Option<String>,
) {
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
        "cron-manager | target={} | a: add | d: delete | r: refresh | q/Esc: quit",
        target.name
    );
    let status = load_error
        .as_ref()
        .or(message.as_ref())
        .cloned()
        .unwrap_or(title);
    frame.render_widget(
        Paragraph::new(status).block(Block::default().borders(Borders::ALL).title("Status")),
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
}

fn render_add_form(frame: &mut Frame<'_>, target: &TargetUser, form: &AddForm) {
    let area = frame.area();
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(10)])
        .split(area);

    frame.render_widget(
        Paragraph::new(format!(
            "cron-manager | target={} | add job | Esc: cancel",
            target.name
        ))
        .block(Block::default().borders(Borders::ALL).title("Status")),
        vertical[0],
    );

    frame.render_widget(
        Paragraph::new(add_form_text(form))
            .wrap(Wrap { trim: false })
            .block(Block::default().borders(Borders::ALL).title("Add")),
        vertical[1],
    );
}

fn render_delete_confirm(frame: &mut Frame<'_>, target: &TargetUser, job: &StatusJob) {
    let area = frame.area();
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(10)])
        .split(area);

    frame.render_widget(
        Paragraph::new(format!(
            "cron-manager | target={} | delete job | y: delete | n/Esc: cancel",
            target.name
        ))
        .block(Block::default().borders(Borders::ALL).title("Status")),
        vertical[0],
    );

    let text = format!(
        "Delete this cron entry?\n\nlabel: {}\nschedule: {} ({})\ncommand: {}\n\nPress y to delete, n or Esc to cancel.",
        job.label,
        job.schedule,
        crontab::describe_schedule(&job.schedule),
        job.command
    );
    frame.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Confirm Delete"),
        ),
        vertical[1],
    );
}

fn add_form_text(form: &AddForm) -> String {
    let mut text = String::new();
    text.push_str(&format!("timezone: {}\n\n", form.timezone));
    text.push_str(match form.step {
        AddStep::Label => "Label (optional). Press Enter to skip.\n",
        AddStep::ScheduleKind => {
            "Schedule type\n  1. Every N minutes\n  2. Every N hours\n  3. Daily at HH:MM\n  4. Weekdays at HH:MM\n  5. Selected weekdays at HH:MM\n  6. Monthly on day N at HH:MM\n  7. Yearly on MM-DD at HH:MM\n  8. On reboot\n  9. Advanced cron expression\n"
        }
        AddStep::EveryMinutes => "Every how many minutes? (1-59)\n",
        AddStep::EveryHours => "Every how many hours? (1-23)\n",
        AddStep::DailyTime => "Time HH:MM\n",
        AddStep::WeekdaysTime => "Time HH:MM\n",
        AddStep::SelectedWeekdaysDays => {
            "Weekdays: 0=Sun, 1=Mon, 2=Tue, 3=Wed, 4=Thu, 5=Fri, 6=Sat\nDays separated by comma, e.g. 1,3,5\n"
        }
        AddStep::SelectedWeekdaysTime => "Time HH:MM\n",
        AddStep::MonthlyDay => "Day of month (1-31)\n",
        AddStep::MonthlyTime => "Time HH:MM\n",
        AddStep::YearlyMonth => "Month (1-12)\n",
        AddStep::YearlyDay => "Day of month (1-31)\n",
        AddStep::YearlyTime => "Time HH:MM\n",
        AddStep::AdvancedExpression => "Cron expression (5 fields or @alias)\n",
        AddStep::Command => "Command to run\n",
        AddStep::Confirm => "Review this cron entry.\n",
    });

    if form.step == AddStep::Confirm {
        text.push('\n');
        text.push_str(&add_summary_text(form));
        text.push_str("\nPress y to add, n or Esc to cancel.\n");
    } else {
        text.push_str(&format!("\n> {}\n", form.input));
        text.push_str("Enter: next | Ctrl+u: clear | Esc: cancel\n");
    }

    if let Some(error) = &form.error {
        text.push_str(&format!("\nError: {error}\n"));
    }
    text
}

fn add_summary_text(form: &AddForm) -> String {
    let mut text = String::new();
    let label = form.label.as_deref().unwrap_or("(auto)");
    text.push_str(&format!("label: {label}\n"));
    if let Some(schedule) = &form.schedule {
        text.push_str(&format!(
            "schedule: {} ({})\n",
            schedule,
            crontab::describe_schedule(schedule)
        ));
        let next = crontab::next_run(schedule, &form.timezone)
            .ok()
            .flatten()
            .map(|next| next.display)
            .unwrap_or_else(|| "on reboot".to_string());
        text.push_str(&format!("next: {next}\n"));
    }
    if let Some(command) = &form.command {
        text.push_str(&format!("command: {command}\n"));
    }
    text
}

fn apply_add_job(target: &TargetUser, form: &AddForm) -> Result<String> {
    crate::context::require_root_for_write()?;
    let schedule = form
        .schedule
        .clone()
        .ok_or_else(|| anyhow::anyhow!("schedule is missing"))?;
    let command = form
        .command
        .clone()
        .ok_or_else(|| anyhow::anyhow!("command is missing"))?;
    let label = form
        .label
        .clone()
        .unwrap_or_else(|| util::first_words(&command, 4, 48));

    let mut job = JobLine {
        schedule,
        command,
        apple_not_on_battery: false,
    };
    crontab::ensure_valid_job(&job)?;

    let mut lines = spool::read_lines(target)?;
    let db = Database::open_for_target(target)?;
    let exe_path = util::current_exe_or_arg0()?;
    crontab::prepare_new_managed_job(&mut job, &db, &exe_path, Some(label.clone()))?;
    drop(db);

    lines.push(CrontabLine::Job(job));
    spool::install_lines(target, lines)?;
    Ok(label)
}

fn apply_delete_job(target: &TargetUser, selected: &StatusJob) -> Result<String> {
    crate::context::require_root_for_write()?;
    let lines = spool::read_lines(target)?;
    match lines.get(selected.line_idx) {
        Some(CrontabLine::Job(current)) if current == &selected.raw => {}
        _ => bail!("crontab changed; refresh and select again"),
    }

    let mut new_lines = lines;
    new_lines.remove(selected.line_idx);
    spool::install_lines(target, new_lines)?;
    if let Some(id) = &selected.id
        && let Ok(db) = Database::open_for_target(target)
    {
        db.delete_job(id).ok();
    }
    Ok(selected.label.clone())
}

fn load_status_jobs(target: &TargetUser) -> Result<Vec<StatusJob>> {
    let timezone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string());
    let lines = spool::read_lines(target)?;
    let db = Database::open_for_target(target).ok();
    let mut jobs = Vec::new();
    for (line_idx, line) in crontab::jobs(&lines) {
        jobs.push(status_job_from_line(line_idx, line, db.as_ref(), &timezone));
    }
    Ok(jobs)
}

fn status_job_from_line(
    line_idx: usize,
    line: &JobLine,
    db: Option<&Database>,
    timezone: &str,
) -> StatusJob {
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
        line_idx,
        raw: line.clone(),
        id,
        label,
        schedule: line.schedule.clone(),
        command,
        next,
        last,
        parse_error,
    }
}

fn parse_usize(input: &str, label: &str, min: usize, max: usize) -> Result<usize> {
    match input.parse::<usize>() {
        Ok(value) if (min..=max).contains(&value) => Ok(value),
        _ => bail!("enter {label} from {min} to {max}"),
    }
}

fn parse_weekdays(input: &str) -> Result<String> {
    let mut days = Vec::new();
    for part in input.split(',') {
        match part.trim().parse::<u8>() {
            Ok(day) if day <= 6 => days.push(day.to_string()),
            _ => bail!("enter comma-separated numbers from 0 to 6"),
        }
    }
    if days.is_empty() {
        bail!("enter at least one weekday");
    }
    days.sort();
    days.dedup();
    Ok(days.join(","))
}

fn parse_hhmm(input: &str) -> Result<(usize, usize)> {
    let Some((h, m)) = input.split_once(':') else {
        bail!("use HH:MM, for example 09:30");
    };
    let hour = h
        .parse::<usize>()
        .map_err(|_| anyhow::anyhow!("hour must be 0-23"))?;
    let minute = m
        .parse::<usize>()
        .map_err(|_| anyhow::anyhow!("minute must be 0-59"))?;
    if hour > 23 || minute > 59 {
        bail!("hour must be 0-23 and minute must be 0-59");
    }
    Ok((hour, minute))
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
    println!("cron-manager target={}", target.name);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hhmm() {
        assert_eq!(parse_hhmm("09:30").unwrap(), (9, 30));
        assert!(parse_hhmm("24:00").is_err());
        assert!(parse_hhmm("9").is_err());
    }

    #[test]
    fn parses_weekdays_sorted_unique() {
        assert_eq!(parse_weekdays("5,1,1,0").unwrap(), "0,1,5");
        assert!(parse_weekdays("1,8").is_err());
    }

    #[test]
    fn add_form_builds_daily_schedule() {
        let mut form = AddForm::new("UTC".to_string());
        form.input = "nightly".to_string();
        form.submit_current();
        assert_eq!(form.step, AddStep::ScheduleKind);

        form.input = "3".to_string();
        form.submit_current();
        assert_eq!(form.step, AddStep::DailyTime);

        form.input = "09:30".to_string();
        form.submit_current();
        assert_eq!(form.step, AddStep::Command);
        assert_eq!(form.schedule.as_deref(), Some("30 9 * * *"));

        form.input = "echo ok".to_string();
        form.submit_current();
        assert_eq!(form.step, AddStep::Confirm);
        assert_eq!(form.command.as_deref(), Some("echo ok"));
        assert!(form.error.is_none());
    }
}
