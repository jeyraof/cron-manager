use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::context::{TargetUser, current_effective_user, ensure_app_paths};
use crate::util;

pub const RUNS_PER_JOB_LIMIT: i64 = 100;
pub const OUTPUT_TAIL_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug)]
pub struct JobRecord {
    pub id: String,
    pub label: String,
    pub schedule: String,
    pub command: String,
    pub wrapped_command: String,
}

#[derive(Clone, Debug)]
pub struct RunRecord {
    pub job_id: String,
    pub started_at: i64,
    pub finished_at: i64,
    pub duration_ms: i64,
    pub exit_code: Option<i64>,
    pub success: bool,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub error: Option<String>,
}

pub struct Database {
    conn: Connection,
    path: PathBuf,
    owner: Option<(u32, u32)>,
}

impl Database {
    pub fn open_for_target(target: &TargetUser) -> Result<Self> {
        let paths = ensure_app_paths(target)?;
        let db = Self::open_at(&paths.db_path, Some((target.uid, target.gid)))?;
        db.fix_ownership()?;
        Ok(db)
    }

    pub fn open_for_current_user() -> Result<Self> {
        let target = current_effective_user()?;
        Self::open_for_target(&target)
    }

    fn open_at(path: &Path, owner: Option<(u32, u32)>) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let conn =
            Connection::open(path).with_context(|| format!("failed to open {}", path.display()))?;
        let db = Self {
            conn,
            path: path.to_path_buf(),
            owner,
        };
        db.configure()?;
        db.migrate()?;
        Ok(db)
    }

    fn configure(&self) -> Result<()> {
        self.conn.pragma_update(None, "journal_mode", "TRUNCATE")?;
        self.conn.pragma_update(None, "auto_vacuum", "FULL")?;
        self.conn.pragma_update(None, "busy_timeout", 5000_i64)?;
        Ok(())
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY,
                label TEXT NOT NULL,
                schedule TEXT NOT NULL,
                command TEXT NOT NULL,
                wrapped_command TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS runs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id TEXT NOT NULL,
                started_at INTEGER NOT NULL,
                finished_at INTEGER NOT NULL,
                duration_ms INTEGER NOT NULL,
                exit_code INTEGER,
                success INTEGER NOT NULL,
                stdout_tail TEXT NOT NULL,
                stderr_tail TEXT NOT NULL,
                stdout_truncated INTEGER NOT NULL,
                stderr_truncated INTEGER NOT NULL,
                error TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_runs_job_finished
                ON runs(job_id, finished_at DESC, id DESC);

            CREATE TABLE IF NOT EXISTS crontab_snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                taken_at INTEGER NOT NULL,
                backup_path TEXT NOT NULL,
                content_bytes INTEGER NOT NULL
            );
            "#,
        )?;
        Ok(())
    }

    pub fn fix_ownership(&self) -> Result<()> {
        if let Some((uid, gid)) = self.owner {
            if self.path.exists() {
                util::chown_path(&self.path, uid, gid)?;
            }
            for suffix in ["-journal", "-wal", "-shm"] {
                let sidecar = PathBuf::from(format!("{}{}", self.path.display(), suffix));
                if sidecar.exists() {
                    util::chown_path(&sidecar, uid, gid)?;
                }
            }
        }
        Ok(())
    }

    pub fn upsert_job(&self, job: &JobRecord) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        self.conn.execute(
            r#"
            INSERT INTO jobs (id, label, schedule, command, wrapped_command, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
            ON CONFLICT(id) DO UPDATE SET
                label = excluded.label,
                schedule = excluded.schedule,
                command = excluded.command,
                wrapped_command = excluded.wrapped_command,
                updated_at = excluded.updated_at
            "#,
            params![
                job.id,
                job.label,
                job.schedule,
                job.command,
                job.wrapped_command,
                now
            ],
        )?;
        self.fix_ownership()?;
        Ok(())
    }

    pub fn get_job(&self, id: &str) -> Result<Option<JobRecord>> {
        self.conn
            .query_row(
                "SELECT id, label, schedule, command, wrapped_command FROM jobs WHERE id = ?1",
                params![id],
                |row| {
                    Ok(JobRecord {
                        id: row.get(0)?,
                        label: row.get(1)?,
                        schedule: row.get(2)?,
                        command: row.get(3)?,
                        wrapped_command: row.get(4)?,
                    })
                },
            )
            .optional()
            .context("failed to fetch job")
    }

    pub fn delete_job(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM jobs WHERE id = ?1", params![id])?;
        self.conn
            .execute("DELETE FROM runs WHERE job_id = ?1", params![id])?;
        self.fix_ownership()?;
        Ok(())
    }

    pub fn record_run(&mut self, run: &RunRecord) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            r#"
            INSERT INTO runs (
                job_id, started_at, finished_at, duration_ms, exit_code, success,
                stdout_tail, stderr_tail, stdout_truncated, stderr_truncated, error
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            "#,
            params![
                run.job_id,
                run.started_at,
                run.finished_at,
                run.duration_ms,
                run.exit_code,
                util::bool_to_i64(run.success),
                run.stdout_tail,
                run.stderr_tail,
                util::bool_to_i64(run.stdout_truncated),
                util::bool_to_i64(run.stderr_truncated),
                run.error,
            ],
        )?;
        tx.execute(
            r#"
            DELETE FROM runs
            WHERE job_id = ?1
              AND id NOT IN (
                  SELECT id FROM runs
                  WHERE job_id = ?1
                  ORDER BY finished_at DESC, id DESC
                  LIMIT ?2
              )
            "#,
            params![run.job_id, RUNS_PER_JOB_LIMIT],
        )?;
        tx.commit()?;
        self.fix_ownership()?;
        Ok(())
    }

    pub fn last_run(&self, job_id: &str) -> Result<Option<RunRecord>> {
        self.conn
            .query_row(
                r#"
                SELECT job_id, started_at, finished_at, duration_ms, exit_code, success,
                       stdout_tail, stderr_tail, stdout_truncated, stderr_truncated, error
                FROM runs
                WHERE job_id = ?1
                ORDER BY finished_at DESC, id DESC
                LIMIT 1
                "#,
                params![job_id],
                row_to_run,
            )
            .optional()
            .context("failed to fetch last run")
    }

    pub fn record_snapshot(&self, backup_path: &Path, content_bytes: usize) -> Result<()> {
        self.conn.execute(
            "INSERT INTO crontab_snapshots (taken_at, backup_path, content_bytes) VALUES (?1, ?2, ?3)",
            params![
                chrono::Utc::now().timestamp(),
                backup_path.display().to_string(),
                content_bytes as i64
            ],
        )?;
        self.conn.execute(
            r#"
            DELETE FROM crontab_snapshots
            WHERE id NOT IN (
                SELECT id FROM crontab_snapshots ORDER BY taken_at DESC, id DESC LIMIT 20
            )
            "#,
            [],
        )?;
        self.fix_ownership()?;
        Ok(())
    }
}

fn row_to_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRecord> {
    let success: i64 = row.get(5)?;
    let stdout_truncated: i64 = row.get(8)?;
    let stderr_truncated: i64 = row.get(9)?;
    Ok(RunRecord {
        job_id: row.get(0)?,
        started_at: row.get(1)?,
        finished_at: row.get(2)?,
        duration_ms: row.get(3)?,
        exit_code: row.get(4)?,
        success: util::i64_to_bool(success),
        stdout_tail: row.get(6)?,
        stderr_tail: row.get(7)?,
        stdout_truncated: util::i64_to_bool(stdout_truncated),
        stderr_truncated: util::i64_to_bool(stderr_truncated),
        error: row.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_run_prunes_to_recent_100_per_job() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state.sqlite");
        let mut db = Database::open_at(&path, None).unwrap();

        for idx in 0..105 {
            db.record_run(&RunRecord {
                job_id: "job-a".to_string(),
                started_at: idx,
                finished_at: idx,
                duration_ms: 10,
                exit_code: Some(0),
                success: true,
                stdout_tail: String::new(),
                stderr_tail: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                error: None,
            })
            .unwrap();
        }

        let count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM runs WHERE job_id = 'job-a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let min_finished: i64 = db
            .conn
            .query_row(
                "SELECT MIN(finished_at) FROM runs WHERE job_id = 'job-a'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(count, RUNS_PER_JOB_LIMIT);
        assert_eq!(min_finished, 5);
    }
}
