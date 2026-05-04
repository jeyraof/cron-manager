use std::ffi::{CStr, CString};
use std::mem::MaybeUninit;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};

use crate::util;

#[derive(Clone, Debug)]
pub struct TargetUser {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

#[derive(Clone, Debug)]
pub struct AppPaths {
    pub app_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub db_path: PathBuf,
    pub lock_path: PathBuf,
}

impl TargetUser {
    pub fn app_paths(&self) -> AppPaths {
        let app_dir = std::env::var_os("CRON_MANAGER_STATE_DIR")
            .map(PathBuf::from)
            .map(|root| root.join(&self.name))
            .unwrap_or_else(|| {
                self.home
                    .join("Library")
                    .join("Application Support")
                    .join("cron-manager")
            });
        AppPaths {
            backups_dir: app_dir.join("backups"),
            db_path: app_dir.join("cron-manager.sqlite"),
            lock_path: app_dir.join(format!("{}.lock", self.name)),
            app_dir,
        }
    }
}

pub fn effective_uid() -> u32 {
    unsafe { libc::geteuid() as u32 }
}

pub fn resolve_target_user(explicit: Option<String>) -> Result<TargetUser> {
    if let Some(name) = explicit {
        return lookup_user_by_name(&name)
            .with_context(|| format!("failed to resolve target user {name}"));
    }

    let euid = effective_uid();
    if euid == 0
        && let Ok(sudo_user) = std::env::var("SUDO_USER")
        && !sudo_user.trim().is_empty()
        && sudo_user != "root"
    {
        return lookup_user_by_name(&sudo_user)
            .with_context(|| format!("failed to resolve SUDO_USER {sudo_user}"));
    }

    lookup_user_by_uid(euid).with_context(|| format!("failed to resolve uid {euid}"))
}

pub fn current_effective_user() -> Result<TargetUser> {
    lookup_user_by_uid(effective_uid())
}

pub fn require_root_for_write() -> Result<()> {
    if effective_uid() != 0 && std::env::var_os("CRON_MANAGER_SPOOL_DIR").is_none() {
        bail!("direct crontab spool writes require root; run with sudo");
    }
    Ok(())
}

pub fn ensure_app_paths(target: &TargetUser) -> Result<AppPaths> {
    let paths = target.app_paths();
    util::ensure_owned_dir(&paths.app_dir, target.uid, target.gid, 0o700)?;
    util::ensure_owned_dir(&paths.backups_dir, target.uid, target.gid, 0o700)?;
    Ok(paths)
}

pub fn lookup_user_by_name(name: &str) -> Result<TargetUser> {
    let cname = CString::new(name).context("username contains NUL byte")?;
    lookup_passwd(|pwd, buf, result| unsafe {
        libc::getpwnam_r(
            cname.as_ptr(),
            pwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            result,
        )
    })?
    .ok_or_else(|| anyhow::anyhow!("user not found: {name}"))
}

pub fn lookup_user_by_uid(uid: u32) -> Result<TargetUser> {
    lookup_passwd(|pwd, buf, result| unsafe {
        libc::getpwuid_r(
            uid,
            pwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            result,
        )
    })?
    .ok_or_else(|| anyhow::anyhow!("uid not found: {uid}"))
}

fn lookup_passwd<F>(mut call: F) -> Result<Option<TargetUser>>
where
    F: FnMut(*mut libc::passwd, &mut [u8], *mut *mut libc::passwd) -> libc::c_int,
{
    let suggested = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let size = if suggested > 0 {
        suggested as usize
    } else {
        16 * 1024
    };
    let mut buf = vec![0u8; size];
    let mut pwd = MaybeUninit::<libc::passwd>::zeroed();
    let mut result: *mut libc::passwd = std::ptr::null_mut();

    let rc = call(pwd.as_mut_ptr(), &mut buf, &mut result);
    if rc != 0 {
        return Err(std::io::Error::from_raw_os_error(rc)).context("getpw lookup failed");
    }
    if result.is_null() {
        return Ok(None);
    }

    let pwd = unsafe { pwd.assume_init() };
    let name = unsafe { CStr::from_ptr(pwd.pw_name) }
        .to_string_lossy()
        .to_string();
    let home = unsafe { CStr::from_ptr(pwd.pw_dir) }
        .to_string_lossy()
        .to_string();

    Ok(Some(TargetUser {
        name,
        uid: pwd.pw_uid,
        gid: pwd.pw_gid,
        home: PathBuf::from(home),
    }))
}
