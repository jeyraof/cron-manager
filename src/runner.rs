use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::db::{Database, OUTPUT_TAIL_BYTES, RunRecord};
use crate::util;

pub fn run_logged_command(job_id: &str, cmd_b64: &str) -> Result<()> {
    let command = String::from_utf8(STANDARD.decode(cmd_b64).context("invalid command base64")?)
        .context("decoded command is not UTF-8")?;

    let started_at = chrono::Utc::now().timestamp();
    let started = Instant::now();
    let output = Command::new("/bin/sh").arg("-c").arg(&command).output();
    let finished_at = chrono::Utc::now().timestamp();
    let duration_ms = started.elapsed().as_millis() as i64;

    let (exit_code, success, stdout, stderr, error) = match output {
        Ok(output) => {
            let exit_code = output
                .status
                .code()
                .map(i64::from)
                .or_else(|| output.status.signal().map(|sig| -i64::from(sig)));
            (
                exit_code,
                output.status.success(),
                output.stdout,
                output.stderr,
                None,
            )
        }
        Err(err) => {
            let message = err.to_string();
            (
                Some(1),
                false,
                Vec::new(),
                message.clone().into_bytes(),
                Some(message),
            )
        }
    };

    io::stdout().write_all(&stdout).ok();
    io::stderr().write_all(&stderr).ok();

    let (stdout_tail, stdout_truncated) = util::truncate_tail(&stdout, OUTPUT_TAIL_BYTES);
    let (stderr_tail, stderr_truncated) = util::truncate_tail(&stderr, OUTPUT_TAIL_BYTES);
    let run = RunRecord {
        job_id: job_id.to_string(),
        started_at,
        finished_at,
        duration_ms,
        exit_code,
        success,
        stdout_tail,
        stderr_tail,
        stdout_truncated,
        stderr_truncated,
        error,
    };

    if let Ok(mut db) = Database::open_for_current_user() {
        let _ = db.record_run(&run);
    }

    let process_exit = match exit_code {
        Some(code) if (0..=255).contains(&code) => code as i32,
        _ => 1,
    };
    std::process::exit(process_exit);
}
