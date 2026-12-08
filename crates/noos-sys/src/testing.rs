//! Windows calls only tests make: inspecting consoles, windows, pipes, processes and accounts.
//!
//! Built only with the `testing` feature, which the tests turn on through their
//! dev-dependency, so the noos binary never has it.

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsHandle, AsRawHandle},
    },
    path::{Path, PathBuf},
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, HANDLE, HWND, LPARAM, WAIT_OBJECT_0},
    Security::{
        GetTokenInformation, ImpersonateLoggedOnUser, LOGON32_LOGON_INTERACTIVE,
        LOGON32_LOGON_NETWORK, LOGON32_PROVIDER_DEFAULT, LogonUserW, RevertToSelf, TOKEN_ELEVATION,
        TOKEN_QUERY, TokenElevation,
    },
    Storage::FileSystem::{GetLongPathNameW, GetShortPathNameW},
    System::{
        Console::{
            AttachConsole, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent, GetConsoleWindow,
            SetConsoleCtrlHandler,
        },
        Pipes::GetNamedPipeServerProcessId,
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
        },
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    },
};

/// A string as the `W` calls take it.
fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// This process attached to another process's console, until dropped.
///
/// A process is attached to at most one console, so a test runs this in a process of its own.
pub struct AttachedConsole(());

/// Attach this process to the console of process `pid`. The error is Windows' own:
/// `ERROR_INVALID_HANDLE` when that process has no console.
pub fn attach_console(pid: u32) -> io::Result<AttachedConsole> {
    // SAFETY: a process ID, and this process's own console state.
    if unsafe { AttachConsole(pid) } == 0 {
        // SAFETY: reads this thread's last error, right after the failed call.
        return Err(io::Error::from_raw_os_error(
            unsafe { GetLastError() } as i32
        ));
    }
    Ok(AttachedConsole(()))
}

impl AttachedConsole {
    /// Press Ctrl+C on this console. It reaches every process on it, this one included, which
    /// ignores it from here on.
    pub fn press_ctrl_c(&self) -> io::Result<()> {
        // SAFETY: no handler, TRUE: this process ignores Ctrl+C; then an event on its console.
        let pressed = unsafe {
            SetConsoleCtrlHandler(None, 1);
            GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0)
        };
        if pressed == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Send the console's window what clicking its close button sends.
    pub fn close_window(&self) -> io::Result<()> {
        // SAFETY: the window of the console this process is attached to, or null.
        let window = unsafe { GetConsoleWindow() };
        if window.is_null() {
            return Err(io::Error::other("the console has no window"));
        }
        // SAFETY: a window handle Windows just gave, and a message that takes no pointers.
        if unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for AttachedConsole {
    fn drop(&mut self) {
        // SAFETY: detaches this process from the console it attached to.
        unsafe { FreeConsole() };
    }
}

/// The process ID of the server end of the pipe `pipe` is connected to.
pub fn pipe_server_pid(pipe: &impl AsHandle) -> io::Result<u32> {
    let mut pid = 0;
    // SAFETY: an open pipe handle, borrowed for the length of the call.
    let found = unsafe {
        GetNamedPipeServerProcessId(pipe.as_handle().as_raw_handle() as HANDLE, &mut pid)
    };
    if found == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

/// Wait up to `limit` for process `pid` to end. A process that is already gone has ended.
pub fn wait_for_exit(pid: u32, limit: Duration) -> bool {
    // SAFETY: a handle opened here and closed here, waited on in between.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return true;
        }
        let waited = WaitForSingleObject(process, limit.as_millis() as u32);
        CloseHandle(process);
        waited == WAIT_OBJECT_0
    }
}

/// The visible top-level windows process `pid` owns.
pub fn visible_windows(pid: u32) -> usize {
    struct Search {
        pid: u32,
        found: usize,
    }

    unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> i32 {
        // SAFETY: `search` is the `Search` `visible_windows` passed, alive for the whole call.
        unsafe {
            let search = &mut *(search as *mut Search);
            let mut owner = 0;
            GetWindowThreadProcessId(window, &mut owner);
            if owner == search.pid && IsWindowVisible(window) != 0 {
                search.found += 1;
            }
        }
        1
    }

    let mut search = Search { pid, found: 0 };
    // SAFETY: `visit` only touches `search`, which outlives the call.
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    search.found
}

/// Whether this process runs as an administrator.
pub fn elevated() -> bool {
    // SAFETY: a token handle opened here and closed here, and a fixed-size struct it fills.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut length = 0;
        let read = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        );
        CloseHandle(token);
        read != 0 && elevation.TokenIsElevated != 0
    }
}

/// End process `pid` at once, with no chance to clean up: the call `taskkill /F` makes.
pub fn terminate(pid: u32) -> io::Result<()> {
    // SAFETY: a handle opened here and closed here, used once in between.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ended = TerminateProcess(process, 1) != 0;
        let error = io::Error::last_os_error();
        CloseHandle(process);
        if !ended {
            return Err(error);
        }
    }
    Ok(())
}

/// A local account logged on, so a test can act as it. Logged off when dropped.
pub struct LoggedOnUser {
    token: HANDLE,
}

impl LoggedOnUser {
    /// Log on as the local account `name`, over the network if Windows allows, or else
    /// interactively.
    pub fn log_on(name: &str, password: &str) -> io::Result<Self> {
        let (user, domain, secret) = (wide(name), wide("."), wide(password));
        let mut token: HANDLE = std::ptr::null_mut();
        let logged_on = [LOGON32_LOGON_NETWORK, LOGON32_LOGON_INTERACTIVE]
            .into_iter()
            .any(|kind| {
                // SAFETY: NUL-terminated strings, and a handle out-parameter.
                unsafe {
                    LogonUserW(
                        user.as_ptr(),
                        domain.as_ptr(),
                        secret.as_ptr(),
                        kind,
                        LOGON32_PROVIDER_DEFAULT,
                        &mut token,
                    ) != 0
                }
            });
        if !logged_on {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { token })
    }

    /// Open `path` for reading as this user.
    ///
    /// # Panics
    ///
    /// If this thread can't go back to being itself afterwards, which would leave every later
    /// test acting as this user.
    pub fn open(&self, path: &Path) -> io::Result<File> {
        // SAFETY: impersonation of this thread only, undone before returning.
        unsafe {
            if ImpersonateLoggedOnUser(self.token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let opened = File::open(path);
            assert!(RevertToSelf() != 0, "stop acting as another user");
            opened
        }
    }
}

impl Drop for LoggedOnUser {
    fn drop(&mut self) {
        // SAFETY: the token LogonUserW returned, closed once.
        unsafe { CloseHandle(self.token) };
    }
}

/// Ask a `W` path call for its answer in a buffer.
fn path_call(
    path: &Path,
    call: unsafe extern "system" fn(*const u16, *mut u16, u32) -> u32,
) -> io::Result<PathBuf> {
    let wide = wide(path.as_os_str());
    let mut out = vec![0u16; 1024];
    // SAFETY: a NUL-terminated path and a buffer of the length given.
    let len = unsafe { call(wide.as_ptr(), out.as_mut_ptr(), out.len() as u32) } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    if len >= out.len() {
        return Err(io::Error::other(format!("{} is too long", path.display())));
    }
    Ok(PathBuf::from(OsString::from_wide(&out[..len])))
}

/// `path` with every 8.3 short name in it lengthened, as `RUNNER~1` to `runneradmin`.
pub fn long_path(path: &Path) -> io::Result<PathBuf> {
    path_call(path, GetLongPathNameW)
}

/// The 8.3 short name Windows gives `path`, such as `LONGFO~1` for `Long folder`, or `path`
/// itself where the volume makes no short names.
pub fn short_path(path: &Path) -> io::Result<PathBuf> {
    path_call(path, GetShortPathNameW)
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn a_short_path_lengthens_back_to_the_same_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("A long folder name");
        std::fs::create_dir(&folder).unwrap();

        let short = short_path(&folder).unwrap();
        assert_eq!(long_path(&short).unwrap(), long_path(&folder).unwrap());
        assert!(long_path(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn a_process_is_waited_for_and_ended() {
        // About 30 seconds of pinging itself, whatever its stdin is.
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert!(!wait_for_exit(child.id(), Duration::from_millis(50)));
        terminate(child.id()).unwrap();
        assert!(wait_for_exit(child.id(), Duration::from_secs(10)));
        child.wait().unwrap();
        assert!(terminate(child.id()).is_err(), "it is gone");
    }

    #[tokio::test]
    async fn a_pipe_s_server_is_this_process() {
        let name = format!(r"\\.\pipe\noos-sys-testing-{}", std::process::id());
        let _server = tokio::net::windows::named_pipe::ServerOptions::new()
            .create(&name)
            .unwrap();
        let client = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&name)
            .unwrap();
        assert_eq!(pipe_server_pid(&client).unwrap(), std::process::id());
    }

    #[test]
    fn a_process_with_no_console_can_t_be_attached_to() {
        // The tests' own process is attached to a console already, or has none: either way
        // attaching to a process ID nothing has fails.
        assert!(attach_console(u32::MAX - 1).is_err());
    }

    #[test]
    fn the_rest_answer() {
        let _ = elevated();
        let _ = visible_windows(std::process::id());
        assert!(LoggedOnUser::log_on("noos-sys-nobody", "wrong").is_err());
    }
}
