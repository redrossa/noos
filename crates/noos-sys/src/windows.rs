use std::{
    ffi::{OsStr, c_void},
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

const SHARED_LIKE_STD: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const APPEND_ONLY: u32 = FILE_GENERIC_WRITE & !FILE_WRITE_DATA;

pub(crate) fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

pub(crate) fn size_u32<T>() -> u32 {
    u32::try_from(size_of::<T>()).expect("a Win32 struct's size fits in a u32")
}

pub(crate) fn last_error() -> io::Error {
    io::Error::last_os_error()
}

struct User {
    token_user_buffer: Vec<u64>,
}

impl User {
    fn current() -> io::Result<User> {
        // SAFETY: a token handle opened and closed here, and a buffer sized by the first call.
        unsafe {
            let mut token: HANDLE = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) == 0 {
                return Err(last_error());
            }
            let mut len = 0;
            GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &raw mut len);
            let mut token_user_buffer = vec![0u64; (len as usize).div_ceil(8)];
            let read = GetTokenInformation(
                token,
                TokenUser,
                token_user_buffer.as_mut_ptr().cast(),
                len,
                &raw mut len,
            );
            let err = last_error();
            CloseHandle(token);
            if read == 0 {
                return Err(err);
            }
            Ok(User { token_user_buffer })
        }
    }

    fn sid(&self) -> PSID {
        // SAFETY: the buffer holds the TOKEN_USER the token wrote, and lives as long as `self`.
        unsafe {
            (*self.token_user_buffer.as_ptr().cast::<TOKEN_USER>())
                .User
                .Sid
        }
    }

    fn sid_as_sddl(&self) -> io::Result<String> {
        // SAFETY: the string Windows allocates is read up to its NUL and then freed.
        unsafe {
            let mut text = ptr::null_mut();
            if ConvertSidToStringSidW(self.sid(), &raw mut text) == 0 {
                return Err(last_error());
            }
            let mut len = 0;
            while *text.add(len) != 0 {
                len += 1;
            }
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Ok(sid)
        }
    }
}

pub struct Private {
    descriptor: PSECURITY_DESCRIPTOR,
}

// SAFETY: the descriptor is memory this value owns and never changes after it is made.
unsafe impl Send for Private {}
// SAFETY: as above; Windows only reads it.
unsafe impl Sync for Private {}

impl Private {
    pub fn object() -> io::Result<Private> {
        Self::for_this_user(|sid| format!("O:{sid}D:P(A;;FA;;;{sid})"))
    }

    fn folder() -> io::Result<Private> {
        Self::for_this_user(|sid| format!("O:{sid}D:P(A;OICI;FA;;;{sid})"))
    }

    fn for_this_user(sddl_for_sid: impl FnOnce(&str) -> String) -> io::Result<Private> {
        let sddl = sddl_for_sid(&User::current()?.sid_as_sddl()?);
        let sddl = wide(OsStr::new(&sddl));
        let mut descriptor = ptr::null_mut();
        // SAFETY: a NUL-terminated string, and an out-parameter Windows allocates into.
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &raw mut descriptor,
                ptr::null_mut(),
            )
        };
        if made == 0 {
            return Err(last_error());
        }
        Ok(Private { descriptor })
    }

    pub fn pipe_instance(&self, name: &Path, first: bool) -> io::Result<NamedPipeServer> {
        let mut attributes = self.attributes();
        let raw: *mut c_void = (&raw mut attributes).cast();
        // SAFETY: the attributes point at this descriptor, which outlives the call.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(name, raw)
        }
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_u32::<SECURITY_ATTRIBUTES>(),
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

fn open_private(path: &Path, access: u32, disposition: u32) -> io::Result<File> {
    let private = Private::object()?;
    let attributes = private.attributes();
    let path = wide(path.as_os_str());
    // SAFETY: a NUL-terminated path and attributes that outlive the call; the new handle is the `File`'s.
    unsafe {
        let handle = CreateFileW(
            path.as_ptr(),
            access,
            SHARED_LIKE_STD,
            &raw const attributes,
            disposition,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        Ok(File::from_raw_handle(handle as RawHandle))
    }
}

pub fn create_new(path: &Path) -> io::Result<File> {
    open_private(path, GENERIC_WRITE, CREATE_NEW)
}

pub fn open_or_create(path: &Path) -> io::Result<File> {
    open_private(path, GENERIC_READ | GENERIC_WRITE, OPEN_ALWAYS)
}

pub fn append(path: &Path) -> io::Result<File> {
    open_private(path, APPEND_ONLY, OPEN_ALWAYS)
}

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
    if unsafe { CreateDirectoryW(wide_path.as_ptr(), &raw const attributes) } != 0 {
        return Ok(());
    }
    let err = last_error();
    if err.raw_os_error() == Some(ERROR_ALREADY_EXISTS.cast_signed()) && path.is_dir() {
        return Ok(());
    }
    Err(err)
}

pub fn owned_by_this_user(pipe: &impl AsHandle) -> io::Result<bool> {
    let handle = pipe.as_handle().as_raw_handle();
    let user = User::current()?;
    // SAFETY: the owner points into the descriptor Windows allocates, freed after the comparison.
    unsafe {
        let mut owner: PSID = ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let got = GetSecurityInfo(
            handle as HANDLE,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &raw mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut descriptor,
        );
        if got != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(got.cast_signed()));
        }
        let same = !owner.is_null() && EqualSid(owner, user.sid()) != 0;
        LocalFree(descriptor);
        Ok(same)
    }
}

pub fn detach_std_handles() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: a handle this process holds, or none; one that can't be changed can't be inherited either.
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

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
