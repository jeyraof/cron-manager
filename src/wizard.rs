use std::io::{self, Write};

use anyhow::{Context, Result};

use crate::context::TargetUser;
use crate::crontab::{self, CrontabLine, JobLine};
use crate::db::Database;
use crate::spool;
use crate::util;

pub fn add_job(target: &TargetUser) -> Result<()> {
    crate::context::require_root_for_write()?;
    let timezone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string());
    println!("Target user: {}", target.name);
    println!("Timezone: {timezone}");

    let label = prompt_optional("Label (optional)")?;
    let schedule = choose_schedule(&timezone)?;
    let command = prompt_nonempty("Command to run")?;
    util::validate_nonempty(&command, "command")?;

    let next = crontab::next_run(&schedule, &timezone)?;
    println!();
    println!("Summary");
    println!("  label: {}", label.as_deref().unwrap_or("(auto)"));
    println!(
        "  schedule: {} ({})",
        schedule,
        crontab::describe_schedule(&schedule)
    );
    println!("  command: {command}");
    println!(
        "  next: {}",
        next.map(|n| n.display)
            .unwrap_or_else(|| "on reboot".to_string())
    );
    if !confirm("Apply this cron entry?")? {
        println!("Cancelled.");
        return Ok(());
    }

    let mut lines = spool::read_lines(target)?;
    let job = JobLine {
        schedule,
        command,
        apple_not_on_battery: false,
    };
    crontab::ensure_valid_job(&job)?;
    lines.push(CrontabLine::Job(job));
    spool::install_lines(target, lines)?;

    if let Some(label) = label {
        println!("Added: {label}");
    } else {
        println!("Added.");
    }
    Ok(())
}

pub fn remove_job(target: &TargetUser) -> Result<()> {
    crate::context::require_root_for_write()?;
    let lines = spool::read_lines(target)?;
    let db = Database::open_for_target(target).ok();
    let jobs = crontab::jobs(&lines).collect::<Vec<_>>();
    if jobs.is_empty() {
        println!("No cron jobs found.");
        return Ok(());
    }

    println!("Target user: {}", target.name);
    println!("Select a cron entry to remove:");
    for (display_idx, (_, job)) in jobs.iter().enumerate() {
        let label = crontab::extract_wrapped_job_id(&job.command)
            .as_deref()
            .and_then(|id| db.as_ref().and_then(|db| db.get_job(id).ok().flatten()))
            .map(|record| record.label)
            .unwrap_or_else(|| util::first_words(&job.command, 5, 64));
        println!(
            "  {}. {} | {} | {}",
            display_idx + 1,
            label,
            job.schedule,
            job.command
        );
    }

    let choice = prompt_usize("Remove number", 1, jobs.len())?;
    let (line_idx, job) = jobs[choice - 1];
    println!("Selected: {} {}", job.schedule, job.command);
    if !confirm("Remove this cron entry?")? {
        println!("Cancelled.");
        return Ok(());
    }

    let removed_id = crontab::extract_wrapped_job_id(&job.command);
    let mut new_lines = lines;
    new_lines.remove(line_idx);
    spool::install_lines(target, new_lines)?;
    if let (Some(db), Some(id)) = (db, removed_id) {
        db.delete_job(&id).ok();
    }
    println!("Removed.");
    Ok(())
}

fn choose_schedule(timezone: &str) -> Result<String> {
    println!();
    println!("Schedule type");
    println!("  1. Every N minutes");
    println!("  2. Every N hours");
    println!("  3. Daily at HH:MM");
    println!("  4. Weekdays at HH:MM");
    println!("  5. Selected weekdays at HH:MM");
    println!("  6. Monthly on day N at HH:MM");
    println!("  7. Yearly on MM-DD at HH:MM");
    println!("  8. On reboot");
    println!("  9. Advanced cron expression");
    let choice = prompt_usize("Choose", 1, 9)?;
    let schedule = match choice {
        1 => {
            let n = prompt_usize("Every how many minutes? (1-59)", 1, 59)?;
            format!("*/{n} * * * *")
        }
        2 => {
            let n = prompt_usize("Every how many hours? (1-23)", 1, 23)?;
            format!("0 */{n} * * *")
        }
        3 => {
            let (hour, minute) = prompt_hhmm("Time HH:MM")?;
            format!("{minute} {hour} * * *")
        }
        4 => {
            let (hour, minute) = prompt_hhmm("Time HH:MM")?;
            format!("{minute} {hour} * * 1-5")
        }
        5 => {
            let days = prompt_weekdays()?;
            let (hour, minute) = prompt_hhmm("Time HH:MM")?;
            format!("{minute} {hour} * * {days}")
        }
        6 => {
            let day = prompt_usize("Day of month (1-31)", 1, 31)?;
            let (hour, minute) = prompt_hhmm("Time HH:MM")?;
            format!("{minute} {hour} {day} * *")
        }
        7 => {
            let month = prompt_usize("Month (1-12)", 1, 12)?;
            let day = prompt_usize("Day (1-31)", 1, 31)?;
            let (hour, minute) = prompt_hhmm("Time HH:MM")?;
            format!("{minute} {hour} {day} {month} *")
        }
        8 => "@reboot".to_string(),
        9 => prompt_nonempty("Cron expression (5 fields or @alias)")?,
        _ => unreachable!(),
    };
    crontab::validate_schedule(&schedule, timezone)?;
    Ok(schedule)
}

fn prompt_weekdays() -> Result<String> {
    println!("Weekdays: 0=Sun, 1=Mon, 2=Tue, 3=Wed, 4=Thu, 5=Fri, 6=Sat");
    loop {
        let input = prompt_nonempty("Days separated by comma, e.g. 1,3,5")?;
        let mut days = Vec::new();
        let mut ok = true;
        for part in input.split(',') {
            match part.trim().parse::<u8>() {
                Ok(day) if day <= 6 => days.push(day.to_string()),
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok && !days.is_empty() {
            days.sort();
            days.dedup();
            return Ok(days.join(","));
        }
        println!("Please enter comma-separated numbers from 0 to 6.");
    }
}

fn prompt_hhmm(label: &str) -> Result<(usize, usize)> {
    loop {
        let input = prompt_nonempty(label)?;
        let Some((h, m)) = input.split_once(':') else {
            println!("Use HH:MM, for example 09:30.");
            continue;
        };
        let hour = h.parse::<usize>();
        let minute = m.parse::<usize>();
        match (hour, minute) {
            (Ok(hour), Ok(minute)) if hour <= 23 && minute <= 59 => return Ok((hour, minute)),
            _ => println!("Hour must be 0-23 and minute must be 0-59."),
        }
    }
}

fn prompt_usize(label: &str, min: usize, max: usize) -> Result<usize> {
    loop {
        let input = prompt_nonempty(label)?;
        match input.parse::<usize>() {
            Ok(value) if (min..=max).contains(&value) => return Ok(value),
            _ => println!("Enter a number from {min} to {max}."),
        }
    }
}

fn prompt_optional(label: &str) -> Result<Option<String>> {
    print!("{label}: ");
    io::stdout().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let trimmed = input.trim().to_string();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed))
    }
}

fn prompt_nonempty(label: &str) -> Result<String> {
    loop {
        print!("{label}: ");
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin()
            .read_line(&mut input)
            .with_context(|| format!("failed to read {label}"))?;
        let trimmed = input.trim().to_string();
        if !trimmed.is_empty() {
            return Ok(trimmed);
        }
        println!("Required.");
    }
}

fn confirm(label: &str) -> Result<bool> {
    loop {
        print!("{label} [y/N]: ");
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        match input.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "" | "n" | "no" => return Ok(false),
            _ => println!("Answer y or n."),
        }
    }
}
