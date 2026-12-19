//! Windows: starting a program with a basic user's rights, in the caller's own console.
//!
//! A node started from an administrator shell would run with administrator rights, and so would
//! the commands members run on it. Windows can't take rights away from a running process, so a
//! node that has them starts itself again with fewer. `runas /trustlevel:0x20000` can't do that
//! for a node in the foreground: it always opens a new console and never returns the program's
//! exit code. This makes the same token `runas` does, a basic user's, and starts the program
//! with it in this console, with this process's environment, working directory and standard
//! handles. Console events such as Ctrl+C reach both, as they reach every process in a console.

use std::{
    ffi::{OsStr, c_void},
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr,
};

use windows_sys::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, LocalFree, WAIT_OBJECT_0},
    Security::{
        AppLocker::{
            SAFER_LEVEL_OPEN, SAFER_LEVELID_NORMALUSER, SAFER_SCOPEID_USER, SaferCloseLevel,
            SaferComputeTokenFromLevel, SaferCreateLevel,
        },
        Authorization::ConvertStringSidToSidW,
        PSID, SAFER_LEVEL_HANDLE, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_MANDATORY_LABEL,
        TokenIntegrityLevel,
    },
    System::{
        Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        Threading::{
            CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, INFINITE,
            PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW, WaitForSingleObject,
        },
    },
};

/// `SE_GROUP_INTEGRITY`: the attribute a token's integrity label carries.
const SE_GROUP_INTEGRITY: u32 = 0x20;

/// A program started by [`spawn`], which this process may wait for.
pub struct BasicUserChild {
    process: OwnedHandle,
    id: u32,
}

impl BasicUserChild {
    /// Its process ID.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Wait for it to end, and give its exit code.
    pub fn wait(&mut self) -> io::Result<u32> {
        let handle = self.process.as_raw_handle();
        // SAFETY: a process handle this value owns, open until it drops.
        unsafe {
            if WaitForSingleObject(handle, INFINITE) != WAIT_OBJECT_0 {
                return Err(io::Error::last_os_error());
            }
            let mut code = 0;
            if GetExitCodeProcess(handle, &mut code) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(code)
        }
    }
}

/// Start `program` with `args`, with a basic user's rights: the Administrators group only
/// denies, administrator privileges are gone, and the integrity level is medium.
///
/// It shares this process's console, environment, working directory and standard input,
/// output and error, which it inherits whether or not they may be inherited otherwise. Like
/// std's `Command`, it also inherits any other handle this process marked inheritable.
pub fn spawn(program: &Path, args: &[&OsStr]) -> io::Result<BasicUserChild> {
    let named =
        |err: io::Error| io::Error::new(err.kind(), format!("{}: {err}", program.display()));
    let token = basic_user_token()?;
    let std_handles = StdHandles::inheritable()?;

    let application: Vec<u16> = program.as_os_str().encode_wide().chain([0]).collect();
    let mut line = command_line(program, args);
    // SAFETY: STARTUPINFOW is plain data, valid zeroed, and its size is set before use.
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = std_handles.0[0];
    startup.hStdOutput = std_handles.0[1];
    startup.hStdError = std_handles.0[2];
    // SAFETY: as above.
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    // SAFETY: a token this function owns; NUL-terminated strings that outlive the call, the
    // command line writable as the call requires; no new console, so it shares this one; a
    // null environment and directory, so it takes this process's.
    let created = unsafe {
        CreateProcessAsUserW(
            token.as_raw_handle(),
            application.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            0,
            ptr::null(),
            ptr::null(),
            &startup,
            &mut info,
        )
    };
    drop(std_handles);
    if created == 0 {
        return Err(named(io::Error::last_os_error()));
    }
    // SAFETY: handles the call just gave this process, each owned once from here on.
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        )
    };
    Ok(BasicUserChild {
        process,
        id: info.dwProcessId,
    })
}

/// A basic user's token, made from this process's own, as `runas /trustlevel:0x20000` makes
/// it, and labelled medium integrity, which that leaves high when User Account Control is off.
fn basic_user_token() -> io::Result<OwnedHandle> {
    // SAFETY: a level opened and closed here; a token handle the call creates for this
    // process, owned once from here on.
    let token = unsafe {
        let mut level: SAFER_LEVEL_HANDLE = ptr::null_mut();
        if SaferCreateLevel(
            SAFER_SCOPEID_USER,
            SAFER_LEVELID_NORMALUSER,
            SAFER_LEVEL_OPEN,
            &mut level,
            ptr::null(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut token: HANDLE = ptr::null_mut();
        let made =
            SaferComputeTokenFromLevel(level, ptr::null_mut(), &mut token, 0, ptr::null_mut());
        let err = io::Error::last_os_error();
        SaferCloseLevel(level);
        if made == 0 {
            return Err(err);
        }
        OwnedHandle::from_raw_handle(token)
    };

    let medium: Vec<u16> = "S-1-16-8192".encode_utf16().chain([0]).collect();
    // SAFETY: a SID Windows allocates from a NUL-terminated string, freed after the call that
    // reads it; a label pointing at it, alive for that call.
    unsafe {
        let mut sid: PSID = ptr::null_mut();
        if ConvertStringSidToSidW(medium.as_ptr(), &mut sid) == 0 {
            return Err(io::Error::last_os_error());
        }
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: SE_GROUP_INTEGRITY,
            },
        };
        let set = SetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            (&label as *const TOKEN_MANDATORY_LABEL).cast::<c_void>(),
            size_of::<TOKEN_MANDATORY_LABEL>() as u32,
        );
        let err = io::Error::last_os_error();
        LocalFree(sid.cast());
        if set == 0 {
            return Err(err);
        }
    }
    Ok(token)
}

/// Inheritable copies of this process's standard input, output and error, for one child, each
/// closed when this drops. A missing one stays null.
struct StdHandles([HANDLE; 3]);

impl StdHandles {
    fn inheritable() -> io::Result<StdHandles> {
        let mut copies = StdHandles([ptr::null_mut(); 3]);
        for (i, which) in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .into_iter()
            .enumerate()
        {
            // SAFETY: a handle of this process, or none; a copy made in this process, which
            // `copies` closes on drop, even when a later one fails.
            unsafe {
                let handle = GetStdHandle(which);
                if handle.is_null()
                    || handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE
                {
                    continue;
                }
                let process = GetCurrentProcess();
                if DuplicateHandle(
                    process,
                    handle,
                    process,
                    &mut copies.0[i],
                    0,
                    1,
                    DUPLICATE_SAME_ACCESS,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok(copies)
    }
}

impl Drop for StdHandles {
    fn drop(&mut self) {
        for handle in self.0 {
            if !handle.is_null() {
                // SAFETY: a copy this value made, closed once.
                unsafe { drop(OwnedHandle::from_raw_handle(handle)) };
            }
        }
    }
}

/// The command line Windows passes `program` with `args`, quoted so that a program parsing it
/// the usual way, as the C runtime and Rust's std do, gets each argument back as given. It
/// ends with a NUL, as `CreateProcessAsUserW` takes it.
pub fn command_line(program: &Path, args: &[&OsStr]) -> Vec<u16> {
    let mut line = Vec::new();
    // The program's name ends at its closing quote: it can't hold a quote itself.
    line.push(u16::from(b'"'));
    line.extend(program.as_os_str().encode_wide());
    line.push(u16::from(b'"'));
    for arg in args {
        line.push(u16::from(b' '));
        quote(&mut line, arg);
    }
    line.push(0);
    line
}

/// One argument, quoted when it's empty or holds a space, tab or quote. Backslashes count only
/// before a quote: there they're doubled, and the quote escaped.
fn quote(line: &mut Vec<u16>, arg: &OsStr) {
    let wide: Vec<u16> = arg.encode_wide().collect();
    let plain = !wide.is_empty()
        && !wide
            .iter()
            .any(|&c| c == b' '.into() || c == b'\t'.into() || c == b'"'.into());
    if plain {
        line.extend(&wide);
        return;
    }
    line.push(u16::from(b'"'));
    let mut backslashes = 0;
    for &c in &wide {
        if c == u16::from(b'\\') {
            backslashes += 1;
            continue;
        }
        let times = if c == u16::from(b'"') {
            backslashes * 2 + 1
        } else {
            backslashes
        };
        line.extend(std::iter::repeat_n(u16::from(b'\\'), times));
        backslashes = 0;
        line.push(c);
    }
    // Before the closing quote, every backslash is doubled.
    line.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes * 2));
    line.push(u16::from(b'"'));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: Vec<u16>) -> String {
        String::from_utf16(&line)
            .unwrap()
            .trim_end_matches('\0')
            .to_string()
    }

    #[test]
    fn arguments_are_quoted_so_they_come_back_as_given() {
        let line = command_line(
            Path::new(r"C:\Program Files\noos\noos.exe"),
            &[
                OsStr::new("start"),
                OsStr::new("two words"),
                OsStr::new(r#"say "hi""#),
                OsStr::new(r"C:\dir\"),
                OsStr::new(r"a\\b"),
                OsStr::new(""),
            ],
        );
        assert_eq!(
            text(line),
            r#""C:\Program Files\noos\noos.exe" start "two words" "say \"hi\"" C:\dir\ a\\b """#
        );
    }
}
