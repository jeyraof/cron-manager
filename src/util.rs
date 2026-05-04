use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub fn chown_path(path: &Path, uid: u32, gid: u32) -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return Ok(());
    }
    let c_path = cstring_path(path)?;
    let rc = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("failed to chown {}", path.display()));
    }
    Ok(())
}

pub fn chmod(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("failed to chmod {:o} {}", mode, path.display()))
}

pub fn touch(path: &Path) -> Result<()> {
    let c_path = cstring_path(path)?;
    let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), std::ptr::null(), 0) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("failed to touch {}", path.display()));
    }
    Ok(())
}

pub fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn truncate_tail(bytes: &[u8], max: usize) -> (String, bool) {
    let truncated = bytes.len() > max;
    let tail = if truncated {
        &bytes[bytes.len() - max..]
    } else {
        bytes
    };
    (String::from_utf8_lossy(tail).to_string(), truncated)
}

pub fn first_words(value: &str, max_words: usize, max_chars: usize) -> String {
    let mut label = value
        .split_whitespace()
        .take(max_words)
        .collect::<Vec<_>>()
        .join(" ");
    if label.is_empty() {
        label = "(empty command)".to_string();
    }
    if label.chars().count() > max_chars {
        label = label.chars().take(max_chars.saturating_sub(3)).collect();
        label.push_str("...");
    }
    label
}

pub fn cstring_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("path contains NUL byte: {}", path.display()))
}

pub fn ensure_owned_dir(path: &Path, uid: u32, gid: u32, mode: u32) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("failed to create {}", path.display()))?;
    chmod(path, mode)?;
    chown_path(path, uid, gid)?;
    Ok(())
}

pub fn current_exe_or_arg0() -> Result<PathBuf> {
    std::env::current_exe().context("failed to locate current executable")
}

pub fn bool_to_i64(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

pub fn i64_to_bool(value: i64) -> bool {
    value != 0
}

pub fn validate_nonempty(value: &str, name: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("{name} must not be empty");
    }
    Ok(())
}
