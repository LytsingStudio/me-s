//! Deletion checks count live child processes, not the persistent terminal shell.

use crate::Result;

pub(crate) fn has_running_children(pid: Option<u32>) -> Result<bool> {
    let Some(pid) = pid else {
        // An unavailable process identity is not evidence that the terminal is idle.
        return Ok(true);
    };
    platform_has_running_children(pid)
}

#[cfg(target_os = "macos")]
fn platform_has_running_children(pid: u32) -> Result<bool> {
    let mut children = vec![0_u32; 32];
    loop {
        let count = unsafe {
            libc::proc_listchildpids(
                pid as libc::pid_t,
                children.as_mut_ptr().cast(),
                std::mem::size_of_val(children.as_slice()) as libc::c_int,
            )
        };
        if count < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // Unlike proc_listpids, proc_listchildpids returns a PID count, not bytes.
        let count = count as usize;
        for &child in &children[..count] {
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of_val(&info) as libc::c_int;
            let read = unsafe {
                libc::proc_pidinfo(
                    child as libc::pid_t,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    (&mut info as *mut libc::proc_bsdinfo).cast(),
                    size,
                )
            };
            if read != size {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ESRCH) {
                    continue;
                }
                return Err(error.into());
            }
            if info.pbi_ppid == pid && info.pbi_status != libc::SZOMB {
                return Ok(true);
            }
        }
        if count < children.len() {
            return Ok(false);
        }
        children.resize(children.len() * 2, 0);
    }
}

#[cfg(target_os = "linux")]
fn platform_has_running_children(pid: u32) -> Result<bool> {
    let tasks = match std::fs::read_dir(format!("/proc/{pid}/task")) {
        Ok(tasks) => tasks,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    for task in tasks {
        let children = match std::fs::read_to_string(task?.path().join("children")) {
            Ok(children) => children,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for child in children.split_whitespace() {
            let child = child.parse::<u32>()?;
            let stat = match std::fs::read_to_string(format!("/proc/{child}/stat")) {
                Ok(stat) => stat,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            // comm may contain spaces and parentheses; fields after its last ')' are stable.
            let mut fields = stat
                .rsplit_once(')')
                .ok_or("invalid process stat")?
                .1
                .split_whitespace();
            let state = fields.next().ok_or("missing process state")?;
            let parent = fields
                .next()
                .ok_or("missing process parent")?
                .parse::<u32>()?;
            if parent == pid && !matches!(state, "Z" | "X") {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(windows)]
fn platform_has_running_children(pid: u32) -> Result<bool> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
    };
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error().into());
    }
    let result = (|| {
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let mut present = unsafe { Process32FirstW(snapshot, &mut entry) };
        while present != 0 {
            if entry.th32ParentProcessID == pid {
                return Ok(true);
            }
            present = unsafe { Process32NextW(snapshot, &mut entry) };
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
            Ok(false)
        } else {
            Err(error.into())
        }
    })();
    unsafe { CloseHandle(snapshot) };
    result
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn platform_has_running_children(_pid: u32) -> Result<bool> {
    Ok(true)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn child_process_check_distinguishes_idle_foreground_and_background() {
        use std::{
            io::Write,
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        let mut shell = Command::new("/bin/sh")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = Some(shell.id());
        assert!(!has_running_children(pid).unwrap());
        shell
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"sleep 0.2\n")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !has_running_children(pid).unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        while has_running_children(pid).unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        shell
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"sleep 0.2 &\n")
            .unwrap();
        while !has_running_children(pid).unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        while has_running_children(pid).unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        shell.stdin.take();
        assert!(shell.wait().unwrap().success());
        assert!(has_running_children(None).unwrap());
    }
}
