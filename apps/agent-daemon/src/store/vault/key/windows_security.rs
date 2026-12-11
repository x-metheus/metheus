//! Builds protected Windows security descriptors for the daemon account.

use std::ffi::c_void;
use std::io;
use std::iter;
use std::mem;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{self, NonNull};
use std::slice;

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, LocalFree};
use windows_sys::Win32::Globalization::lstrlenW;
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub(super) fn account_sid() -> io::Result<String> {
    let mut token = ptr::null_mut();
    // SAFETY: The process pseudo-handle is valid and token is a writable out-parameter.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken succeeded and transferred ownership of the token.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut length = 0;
    // SAFETY: A null buffer with zero capacity requests the required buffer size.
    let sized = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &mut length,
        )
    };
    let sizing_error = io::Error::last_os_error();
    if sized != 0 || sizing_error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
        return Err(sizing_error);
    }
    if (length as usize) < mem::size_of::<TOKEN_USER>() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // TOKEN_USER contains a SID pointer. Use storage aligned for that pointer.
    let mut buffer = vec![0usize; (length as usize).div_ceil(mem::size_of::<usize>())];
    // SAFETY: The aligned allocation can hold length bytes and the token is open.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut sid = ptr::null_mut();
    // SAFETY: On success the buffer begins with an initialized TOKEN_USER and
    // owns the SID it points to for the duration of the conversion.
    let converted = unsafe {
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)
    };
    if converted == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The conversion succeeded and transferred its LocalFree allocation.
    let sid = unsafe { LocalAllocation::new(sid.cast()) }?;
    let text = sid.as_ptr().cast::<u16>();
    // SAFETY: The converted SID is a NUL-terminated UTF-16 string owned by sid.
    let text = unsafe { slice::from_raw_parts(text, lstrlenW(text) as usize) };
    String::from_utf16(text).map_err(|_| io::ErrorKind::InvalidData.into())
}

pub(super) fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(iter::once(0)).collect()
}

/// Owns a security descriptor granting access only to the account SID.
pub(super) struct OwnerSecurity(LocalAllocation);

impl OwnerSecurity {
    pub(super) fn for_sid(sid: &str) -> io::Result<Self> {
        // Set the owner explicitly and disable inheritance. Only this SID receives access.
        let sddl = wide_string(&format!("O:{sid}D:P(A;;GA;;;{sid})"));
        let mut descriptor = ptr::null_mut();
        // SAFETY: sddl is NUL-terminated and descriptor is a writable out-parameter.
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if converted == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The conversion succeeded and transferred its LocalFree allocation.
        unsafe { LocalAllocation::new(descriptor) }.map(Self)
    }

    pub(super) fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    pub(super) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.as_ptr(),
            bInheritHandle: 0,
        }
    }
}

pub(super) struct LocalAllocation(NonNull<c_void>);

impl LocalAllocation {
    /// # Safety
    /// A non-null pointer must be an owned Win32 allocation releasable with `LocalFree`.
    pub(super) unsafe fn new(pointer: *mut c_void) -> io::Result<Self> {
        NonNull::new(pointer)
            .map(Self)
            .ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    pub(super) fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: This is the sole release of the owned Win32 allocation.
        unsafe { LocalFree(self.as_ptr()) };
    }
}
