//! A helper process that cannot outlive the app. The app may end without
//! running destructors (`std::process::exit`, a crash, the updater), so the OS
//! is asked to take the child down with it: a kill-on-close job on Windows, a
//! parent-death signal on Linux. macOS has neither; there the app stops the
//! child on exit, and [`kill_stale`] clears one left behind by a crash.

use std::path::Path;
use tokio::process::{Child, Command};

pub(super) struct Confined {
    pub(super) child: Child,
    #[cfg(windows)]
    _job: Option<std::os::windows::io::OwnedHandle>,
}

#[cfg(windows)]
pub(super) fn spawn(mut command: Command) -> std::io::Result<Confined> {
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    command.creation_flags(CREATE_NO_WINDOW).kill_on_drop(true);
    let child = command.spawn()?;
    let job = kill_on_close_job(&child);
    if let Err(e) = &job {
        tracing::warn!("mcp tunnel: no kill-on-close job for the child: {e}");
    }
    Ok(Confined {
        child,
        _job: job.ok(),
    })
}

/// Put `child` in a job that ends it when the job's last handle closes, which
/// Windows does for us however this process ends.
#[cfg(windows)]
fn kill_on_close_job(child: &Child) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    let process = child
        .raw_handle()
        .ok_or_else(|| std::io::Error::other("the process already ended"))?;
    // SAFETY: plain Win32 calls. The job handle is checked and then owned, the
    // limits struct is a zeroed C struct that outlives the call reading it, and
    // `process` stays open for as long as `child` is borrowed.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(job.as_raw_handle(), process) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }
}

/// Call it from an async task, never from `spawn_blocking`: on Linux the signal
/// is sent when the *thread* that spawned the child ends, and tokio ends idle
/// blocking threads after a few seconds.
#[cfg(not(windows))]
pub(super) fn spawn(mut command: Command) -> std::io::Result<Confined> {
    command.kill_on_drop(true);
    #[cfg(target_os = "linux")]
    // SAFETY: prctl is async-signal-safe and touches no memory of ours.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    Ok(Confined {
        child: command.spawn()?,
    })
}

/// End a child an earlier run left behind: the process named by `pid_file`,
/// and only if it still runs `binary` (process ids are reused).
#[cfg(target_os = "macos")]
pub(super) async fn kill_stale(pid_file: &Path, binary: &Path) {
    let Ok(text) = tokio::fs::read_to_string(pid_file).await else {
        return;
    };
    let Ok(pid) = text.trim().parse::<u32>() else {
        return;
    };
    let pid = pid.to_string();
    let listed = Command::new("/bin/ps")
        .args(["-p", &pid, "-o", "command="])
        .output()
        .await;
    if listed
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).starts_with(&*binary.to_string_lossy()))
    {
        // Two on one tunnel would take each other's requests, so wait for it.
        let _ = Command::new("/bin/kill").arg(&pid).status().await;
        for _ in 0..30 {
            let there = Command::new("/bin/kill").args(["-0", &pid]).status().await;
            if !there.is_ok_and(|s| s.success()) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let _ = Command::new("/bin/kill").args(["-9", &pid]).status().await;
    }
    let _ = tokio::fs::remove_file(pid_file).await;
}

/// Nothing to do where the OS ends the child with the app.
#[cfg(not(target_os = "macos"))]
pub(super) async fn kill_stale(_pid_file: &Path, _binary: &Path) {}
