// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Set the owner's permissions at creation. Never replace a pre-existing ACL.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::mem::size_of_val;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::{LocalFree, INVALID_HANDLE_VALUE},
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "Use a private database folder created by Trail")
}

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: The Windows security APIs below return allocations for LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

/// The SID points into the buffer, so keep both on this stack for the callback.
fn user<T>(use_sid: impl FnOnce(PSID) -> io::Result<T>) -> io::Result<T> {
    let mut handle = null_mut();
    // SAFETY: Query our own process token into a dedicated out parameter.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken returned an owned, non-null handle.
    let token = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut bytes = [0usize; 64];
    let mut returned = 0;
    // SAFETY: The buffer is pointer-aligned and larger than TOKEN_USER plus the
    // maximum SID. TokenUser initializes the structure and its embedded SID.
    unsafe {
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            bytes.as_mut_ptr().cast(),
            size_of_val(&bytes) as u32,
            &mut returned,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sid = (*bytes.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        use_sid(sid)
    }
}

fn descriptor() -> io::Result<Local> {
    user(|sid| {
        let mut text = null_mut();
        // SAFETY: sid remains valid for this callback. The result is a terminated
        // UTF-16 SID which is owned until the local allocation is released.
        let owner = unsafe {
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _allocated = Local(text.cast());
            let mut len = 0;
            while *text.add(len) != 0 {
                len += 1;
            }
            String::from_utf16(std::slice::from_raw_parts(text, len)).map_err(|_| denied())?
        };
        // Protected DACL, one full-control entry. SQLite creates files in this
        // directory, so the entry must apply to both files and subdirectories.
        let rule = format!("O:{owner}D:P(A;OICI;FA;;;{owner})\0").encode_utf16().collect::<Vec<_>>();
        let mut result = null_mut();
        // SAFETY: The rule has a trailing NUL and the API allocates the descriptor.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(rule.as_ptr(), SDDL_REVISION_1, &mut result, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Local(result))
    })
}

fn attributes(desc: &Local) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: desc.0,
        bInheritHandle: 0,
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub(super) fn create_directory(path: &Path) -> io::Result<()> {
    let desc = descriptor()?;
    // SAFETY: Both the validated local path and descriptor live through creation.
    if unsafe { CreateDirectoryW(wide(path).as_ptr(), &attributes(&desc)) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn create_file(path: &Path) -> io::Result<File> {
    let desc = descriptor()?;
    // SAFETY: All arguments live through the call. CREATE_NEW cannot open an existing entry.
    let raw = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            FILE_GENERIC_WRITE | READ_CONTROL,
            0,
            &attributes(&desc),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The newly created file handle is transferred exactly once.
    Ok(unsafe { File::from_raw_handle(raw) })
}

pub(super) fn private(file: &File, directory: bool) -> io::Result<()> {
    user(|sid| {
        let mut owner = null_mut();
        let mut dacl = null_mut();
        let mut descriptor = null_mut();
        // SAFETY: GetSecurityInfo initializes the descriptor and interior owner
        // and ACL pointers. They remain live until the single LocalFree below.
        let error = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let _allocated = Local(descriptor);
        // SAFETY: Read the one ACE only after checking the returned system ACL
        // and its type. Every SID stays within its owning descriptor or token.
        unsafe {
            if owner.is_null() || dacl.is_null() || EqualSid(owner, sid) == 0 || (*dacl).AceCount != 1 {
                return Err(denied());
            }
            let mut raw = null_mut();
            if GetAce(dacl, 0, &mut raw) == 0
                || raw.is_null()
                || u32::from((*raw.cast::<ACE_HEADER>()).AceType) != windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE
            {
                return Err(denied());
            }
            let ace = &*raw.cast::<ACCESS_ALLOWED_ACE>();
            let flags = u32::from(ace.Header.AceFlags);
            let inheritable = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
            let sid_offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            if usize::from(ace.Header.AceSize) < sid_offset + GetLengthSid(sid) as usize
                || EqualSid(raw.byte_add(sid_offset), sid) == 0
                || ace.Mask != FILE_ALL_ACCESS
                || flags & !(inheritable | INHERITED_ACE) != 0
                || (directory && flags & inheritable != inheritable)
            {
                return Err(denied());
            }
        }
        Ok(())
    })
}
