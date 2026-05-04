use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use fs2::FileExt;
use tempfile::Builder;

use crate::context::{TargetUser, ensure_app_paths, require_root_for_write};
use crate::crontab::{CrontabLine, parse_crontab, render_crontab, wrap_jobs_for_apply};
use crate::db::Database;
use crate::util;

pub fn read_lines(target: &TargetUser) -> Result<Vec<CrontabLine>> {
    let content = read_crontab_content(target)?;
    Ok(parse_crontab(&content))
}

pub fn read_crontab_content(target: &TargetUser) -> Result<String> {
    let path = spool_path(target);
    match fs::read_to_string(&path) {
        Ok(content) => Ok(content),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err)
            if err.kind() == std::io::ErrorKind::PermissionDenied
                && crate::context::effective_uid() == target.uid =>
        {
            read_with_crontab_l()
        }
        Err(err) => Err(err).with_context(|| format!("failed to read {}", path.display())),
    }
}

pub fn install_lines(target: &TargetUser, lines: Vec<CrontabLine>) -> Result<()> {
    require_root_for_write()?;
    let paths = ensure_app_paths(target)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&paths.lock_path)
        .with_context(|| format!("failed to open lock {}", paths.lock_path.display()))?;
    util::chown_path(&paths.lock_path, target.uid, target.gid)?;
    lock.lock_exclusive()
        .with_context(|| format!("failed to lock {}", paths.lock_path.display()))?;

    let db = Database::open_for_target(target)?;
    let exe_path = util::current_exe_or_arg0()?;
    let prepared = wrap_jobs_for_apply(lines, &db, &exe_path)?;
    let rendered = render_crontab(&prepared);
    write_spool(target, &rendered, &db)?;
    lock.unlock().ok();
    Ok(())
}

pub fn spool_path(target: &TargetUser) -> PathBuf {
    spool_dir().join(&target.name)
}

fn spool_dir() -> PathBuf {
    std::env::var_os("CRON_MANAGER_SPOOL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/at/tabs"))
}

fn read_with_crontab_l() -> Result<String> {
    let output = std::process::Command::new("crontab")
        .arg("-l")
        .output()
        .context("failed to run crontab -l fallback")?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.to_ascii_lowercase().contains("no crontab") {
        return Ok(String::new());
    }
    Err(anyhow::anyhow!(
        "crontab -l fallback failed: {}",
        stderr.trim()
    ))
}

fn write_spool(target: &TargetUser, content: &str, db: &Database) -> Result<()> {
    let dir = spool_dir();
    fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let path = spool_path(target);
    backup_current(target, &path, db)?;

    let mut tmp = Builder::new()
        .prefix(".cron-manager-")
        .tempfile_in(&dir)
        .with_context(|| format!("failed to create temp file in {}", dir.display()))?;
    tmp.write_all(content.as_bytes())?;
    tmp.as_file_mut().sync_all()?;
    util::chmod(tmp.path(), 0o600)?;
    util::chown_path(tmp.path(), target.uid, target.gid)?;

    tmp.persist(&path)
        .map_err(|err| anyhow::anyhow!("failed to replace {}: {err}", path.display()))?;
    util::chmod(&path, 0o600)?;
    util::chown_path(&path, target.uid, target.gid)?;
    util::touch(&dir)?;
    Ok(())
}

fn backup_current(target: &TargetUser, path: &Path, db: &Database) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let content = fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    let paths = ensure_app_paths(target)?;
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
    let backup = paths
        .backups_dir
        .join(format!("{}-{}.crontab", target.name, stamp));
    let mut file = File::create(&backup)
        .with_context(|| format!("failed to create backup {}", backup.display()))?;
    file.write_all(&content)?;
    file.sync_all()?;
    util::chmod(&backup, 0o600)?;
    util::chown_path(&backup, target.uid, target.gid)?;
    db.record_snapshot(&backup, content.len())?;
    Ok(())
}
