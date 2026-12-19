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
    Foundation::{
        DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
        WAIT_OBJECT_0,
    },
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

use crate::windows::{last_error, size_u32, wide};

const SE_GROUP_INTEGRITY: u32 = 0x20;
const MEDIUM_INTEGRITY_SID: &str = "S-1-16-8192";
const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;
const SPACE: u16 = b' ' as u16;
const TAB: u16 = b'\t' as u16;
const INHERIT: i32 = 1;
const SAME_CONSOLE: u32 = 0;

pub struct BasicUserChild {
    process: OwnedHandle,
    id: u32,
}

impl BasicUserChild {
    #[must_use]
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn wait(&mut self) -> io::Result<u32> {
        let handle = self.process.as_raw_handle();
        // SAFETY: a process handle this value owns, open until it drops.
        unsafe {
            if WaitForSingleObject(handle, INFINITE) != WAIT_OBJECT_0 {
                return Err(last_error());
            }
            let mut code = 0;
            if GetExitCodeProcess(handle, &raw mut code) == 0 {
                return Err(last_error());
            }
            Ok(code)
        }
    }
}

pub fn spawn(program: &Path, args: &[&OsStr]) -> io::Result<BasicUserChild> {
    let naming_program =
        |err: io::Error| io::Error::new(err.kind(), format!("{}: {err}", program.display()));
    let token = basic_user_token()?;
    let std_handles = StdHandles::inheritable_copies()?;
    let application = wide(program.as_os_str());
    let mut line = command_line(program, args);
    // SAFETY: STARTUPINFOW is plain data, valid zeroed, and its size is set before use.
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = size_u32::<STARTUPINFOW>();
    startup.dwFlags = STARTF_USESTDHANDLES;
    [startup.hStdInput, startup.hStdOutput, startup.hStdError] = std_handles.0;
    // SAFETY: PROCESS_INFORMATION is plain data, valid zeroed, and only written by the call.
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: an owned token; NUL-terminated strings that outlive the call; null environment and directory, so this process's.
    let created = unsafe {
        CreateProcessAsUserW(
            token.as_raw_handle(),
            application.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            INHERIT,
            SAME_CONSOLE,
            ptr::null(),
            ptr::null(),
            &raw const startup,
            &raw mut info,
        )
    };
    drop(std_handles);
    if created == 0 {
        return Err(naming_program(last_error()));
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

fn basic_user_token() -> io::Result<OwnedHandle> {
    let token = safer_normal_user_token()?;
    label_medium_integrity(&token)?;
    Ok(token)
}

fn safer_normal_user_token() -> io::Result<OwnedHandle> {
    // SAFETY: a level opened and closed here; the token the call creates is owned once from here on.
    unsafe {
        let mut level: SAFER_LEVEL_HANDLE = ptr::null_mut();
        if SaferCreateLevel(
            SAFER_SCOPEID_USER,
            SAFER_LEVELID_NORMALUSER,
            SAFER_LEVEL_OPEN,
            &raw mut level,
            ptr::null(),
        ) == 0
        {
            return Err(last_error());
        }
        let mut token: HANDLE = ptr::null_mut();
        let made =
            SaferComputeTokenFromLevel(level, ptr::null_mut(), &raw mut token, 0, ptr::null_mut());
        let err = last_error();
        SaferCloseLevel(level);
        if made == 0 {
            return Err(err);
        }
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

fn label_medium_integrity(token: &OwnedHandle) -> io::Result<()> {
    let medium = wide(MEDIUM_INTEGRITY_SID);
    // SAFETY: a SID Windows allocates from a NUL-terminated string, freed after the one call that reads it.
    unsafe {
        let mut sid: PSID = ptr::null_mut();
        if ConvertStringSidToSidW(medium.as_ptr(), &raw mut sid) == 0 {
            return Err(last_error());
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
            (&raw const label).cast::<c_void>(),
            size_u32::<TOKEN_MANDATORY_LABEL>(),
        );
        let err = last_error();
        LocalFree(sid.cast());
        if set == 0 {
            return Err(err);
        }
    }
    Ok(())
}

struct StdHandles([HANDLE; 3]);

impl StdHandles {
    fn inheritable_copies() -> io::Result<StdHandles> {
        let mut copies = StdHandles([ptr::null_mut(); 3]);
        for (copy, which) in
            copies
                .0
                .iter_mut()
                .zip([STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE])
        {
            // SAFETY: a handle of this process, or none; each copy is closed when `copies` drops.
            unsafe {
                let handle = GetStdHandle(which);
                if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                    continue;
                }
                let process = GetCurrentProcess();
                if DuplicateHandle(
                    process,
                    handle,
                    process,
                    copy,
                    0,
                    INHERIT,
                    DUPLICATE_SAME_ACCESS,
                ) == 0
                {
                    return Err(last_error());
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

#[must_use]
pub fn command_line(program: &Path, args: &[&OsStr]) -> Vec<u16> {
    let mut line = vec![QUOTE];
    line.extend(program.as_os_str().encode_wide());
    line.push(QUOTE);
    for arg in args {
        line.push(SPACE);
        push_quoted(&mut line, arg);
    }
    line.push(0);
    line
}

fn push_quoted(line: &mut Vec<u16>, arg: &OsStr) {
    let units: Vec<u16> = arg.encode_wide().collect();
    let needs_quotes = units.is_empty() || units.iter().any(|&c| [SPACE, TAB, QUOTE].contains(&c));
    if !needs_quotes {
        line.extend(&units);
        return;
    }
    line.push(QUOTE);
    let mut pending_backslashes = 0;
    for &unit in &units {
        if unit == BACKSLASH {
            pending_backslashes += 1;
            continue;
        }
        let backslashes = if unit == QUOTE {
            pending_backslashes * 2 + 1
        } else {
            pending_backslashes
        };
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        pending_backslashes = 0;
        line.push(unit);
    }
    line.extend(std::iter::repeat_n(BACKSLASH, pending_backslashes * 2));
    line.push(QUOTE);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &[u16]) -> String {
        String::from_utf16(line)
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
            text(&line),
            r#""C:\Program Files\noos\noos.exe" start "two words" "say \"hi\"" C:\dir\ a\\b """#
        );
    }
}
