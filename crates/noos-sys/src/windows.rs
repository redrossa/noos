//! Windows: keeping a node's files and its pipe to the user who runs it, and the console
//! calls a node needs.
//!
//! On Unix a mode does this: `0600` for a file, `0700` for the data directory. Windows has no
//! modes; who may open something is its access list, and a new file takes the list of the
//! folder it is created in. A data directory may well be a folder other users can read, so a
//! file that took its folder's list would be theirs to read too.
//!
//! So everything private is created with a list of its own, protected from inheriting any
//! other: one entry, giving the user this process runs as full access, and that user as its
//! owner. It is set in the same call that creates the file, so there is no moment in which the
//! file exists with its folder's list, and no handle another user could have opened in it.

use std::{
    ffi::c_void,
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsHandle, AsRawHandle, FromRawHandle, RawHandle},
    },
    path::Path,
    ptr,
};

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, HANDLE,
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, LocalFree, SetHandleInformation,
    },
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
        },
        EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA, OPEN_ALWAYS,
    },
    System::{
        Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            SetConsoleCtrlHandler,
        },
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

/// The user this process runs as, from its access token.
struct User {
    /// The `TOKEN_USER` the token reported, in memory aligned for it.
    token_user: Vec<u64>,
}

impl User {
    fn current() -> io::Result<User> {
        // SAFETY: a token handle opened and closed here, and a buffer sized by the first call.
        unsafe {
            let mut token: HANDLE = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }

            let mut len = 0;
            GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut len);
            let mut token_user = vec![0u64; (len as usize).div_ceil(8)];
            let read = GetTokenInformation(
                token,
                TokenUser,
                token_user.as_mut_ptr().cast(),
                len,
                &mut len,
            );
            let err = io::Error::last_os_error();
            CloseHandle(token);

            if read == 0 {
                return Err(err);
            }
            Ok(User { token_user })
        }
    }

    fn sid(&self) -> PSID {
        // SAFETY: the buffer holds the TOKEN_USER the token wrote, and lives as long as `self`.
        unsafe { (*self.token_user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    /// The SID as text, `S-1-5-21-...`, the way an access list in SDDL names it.
    fn sid_text(&self) -> io::Result<String> {
        // SAFETY: the string Windows allocates is read up to its NUL and then freed.
        unsafe {
            let mut text = ptr::null_mut();
            if ConvertSidToStringSidW(self.sid(), &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Ok(sid)
        }
    }
}

/// A security descriptor that lets in the user this process runs as, and nobody else.
pub struct Private {
    descriptor: PSECURITY_DESCRIPTOR,
}

// SAFETY: the descriptor is memory this value owns and never changes after it is made.
unsafe impl Send for Private {}
// SAFETY: as above; Windows only reads it.
unsafe impl Sync for Private {}

impl Private {
    /// For one file or pipe.
    pub fn object() -> io::Result<Private> {
        Self::with(|sid| format!("O:{sid}D:P(A;;FA;;;{sid})"))
    }

    /// For a folder, and for what is then created in it.
    fn folder() -> io::Result<Private> {
        Self::with(|sid| format!("O:{sid}D:P(A;OICI;FA;;;{sid})"))
    }

    /// The descriptor `sddl` describes for this user's SID. `P` protects the list from
    /// inheriting the parent's entries; `FA` is full access.
    fn with(sddl: impl FnOnce(&str) -> String) -> io::Result<Private> {
        let sddl = sddl(&User::current()?.sid_text()?);
        let sddl = wide(std::ffi::OsStr::new(&sddl));
        let mut descriptor = ptr::null_mut();
        // SAFETY: a NUL-terminated string, and an out-parameter Windows allocates into.
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if made == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Private { descriptor })
    }

    /// One instance of the pipe `name`, open to this descriptor's user only and to nobody on
    /// another PC. `first` asks that it be the pipe's first instance, failing if the name is
    /// already taken.
    pub fn pipe_instance(&self, name: &Path, first: bool) -> io::Result<NamedPipeServer> {
        let mut attributes = self.attributes();
        let raw: *mut c_void = (&mut attributes as *mut SECURITY_ATTRIBUTES).cast();
        // SAFETY: the attributes point at this descriptor, which outlives the call.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(name, raw)
        }
    }

    /// The attributes a create call takes, pointing at this descriptor: keep `self` alive
    /// for as long as they are used.
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor,
            bInheritHandle: 0,
        }
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW, freed once.
        unsafe { LocalFree(self.descriptor) };
    }
}

/// A path as the `W` calls take it.
fn wide(path: &std::ffi::OsStr) -> Vec<u16> {
    path.encode_wide().chain([0]).collect()
}

/// Create or open the file at `path` with `access`, private to this user if it is created.
fn open(path: &Path, access: u32, disposition: u32) -> io::Result<File> {
    let private = Private::object()?;
    let attributes = private.attributes();
    let path = wide(path.as_os_str());

    // SAFETY: a NUL-terminated path and attributes that outlive the call. The handle is new
    // and owned by the `File` from here.
    unsafe {
        let handle = CreateFileW(
            path.as_ptr(),
            access,
            // What std opens files with, so these behave like every other file noos opens.
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes,
            disposition,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(handle as RawHandle))
    }
}

/// A new file to write, failing if it already exists: what `create_new` and mode `0600` are on
/// Unix.
pub fn create_new(path: &Path) -> io::Result<File> {
    open(path, GENERIC_WRITE, CREATE_NEW)
}

/// The file at `path` to read and write, created private if it is not there.
pub fn open_or_create(path: &Path) -> io::Result<File> {
    open(path, GENERIC_READ | GENERIC_WRITE, OPEN_ALWAYS)
}

/// The file at `path` to append to, created private if it is not there: what std's `append`
/// asks for, every write going to the end.
pub fn append(path: &Path) -> io::Result<File> {
    open(path, FILE_GENERIC_WRITE & !FILE_WRITE_DATA, OPEN_ALWAYS)
}

/// Create the folder at `path`, and its parents, with the folder private to this user and
/// what is created in it private too. A folder that is already there is left as it is, as
/// Unix leaves the mode of one.
pub fn create_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }

    let private = Private::folder()?;
    let attributes = private.attributes();
    let wide_path = wide(path.as_os_str());
    // SAFETY: a NUL-terminated path and attributes that outlive the call.
    if unsafe { CreateDirectoryW(wide_path.as_ptr(), &attributes) } != 0 {
        return Ok(());
    }

    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) && path.is_dir() {
        return Ok(());
    }
    Err(err)
}

/// Whether the pipe `pipe` is connected to is owned by the user this process runs as.
///
/// A pipe's name is anyone's to take, so another user could create a node's pipe before the
/// node does and answer in its place. A node creates its pipe owned by its own user, so a
/// command checks that before it sends anything, an invite code included.
pub fn owned_by_this_user(pipe: &impl AsHandle) -> io::Result<bool> {
    let handle = pipe.as_handle().as_raw_handle();
    let user = User::current()?;

    // SAFETY: the owner points into the descriptor Windows allocates, which is freed after
    // the comparison.
    unsafe {
        let mut owner: PSID = ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let got = GetSecurityInfo(
            handle as HANDLE,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        );
        if got != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(got as i32));
        }

        let same = !owner.is_null() && EqualSid(owner, user.sid()) != 0;
        LocalFree(descriptor);
        Ok(same)
    }
}

/// Stop this process's stdin, stdout and stderr being inherited by the processes it starts.
///
/// A child on Windows inherits every handle of its parent that may be inherited, these
/// included. A node started from a command holding them would hold open whatever reads the
/// command's output, a pipe in a script say, so `noos start | more` would never end.
pub fn detach_std_handles() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: a handle this process holds, or none; one that is not there, or that cannot
        // be changed, is one nothing can inherit through here anyway.
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// Let Ctrl+C reach this process's handlers even if whatever started it chose to ignore it.
///
/// Ignoring Ctrl+C is inherited on Windows, and a process started in a new process group
/// begins ignoring it, so a node in the foreground has to say it wants it.
pub fn honour_ctrl_c() {
    // SAFETY: no handler, FALSE: clears this process's flag to ignore Ctrl+C.
    unsafe {
        SetConsoleCtrlHandler(None, 0);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    #[test]
    fn a_private_file_is_created_once_and_reopened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");

        create_new(&path).unwrap().write_all(b"one").unwrap();
        assert_eq!(
            create_new(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        append(&path).unwrap().write_all(b" two").unwrap();

        let mut text = String::new();
        open_or_create(&path)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "one two");
    }

    #[test]
    fn a_private_folder_and_its_parents_are_created_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("data");

        create_dir(&path).unwrap();
        std::fs::write(path.join("inside"), b"x").unwrap();
        create_dir(&path).unwrap();
        assert!(
            path.join("inside").is_file(),
            "an existing folder is left as it is"
        );
    }

    #[tokio::test]
    async fn a_pipe_this_user_made_is_owned_by_this_user() {
        let name = format!(r"\\.\pipe\noos-sys-test-{}", std::process::id());
        let private = Private::object().unwrap();
        let _server = private.pipe_instance(Path::new(&name), true).unwrap();
        assert!(
            private.pipe_instance(Path::new(&name), true).is_err(),
            "a first instance fails when the name is taken"
        );

        let client = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&name)
            .unwrap();
        assert!(owned_by_this_user(&client).unwrap());
    }

    #[test]
    fn console_calls_succeed_with_or_without_a_console() {
        detach_std_handles();
        honour_ctrl_c();
    }
}
