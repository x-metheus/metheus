//! Publishes a new Vault key file with a protected owner-only Windows DACL.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write as _};
use std::mem;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr;

use cap_std::fs::Dir;
use metheus_credential_files::ensure_dir_identity;
use uuid::Uuid;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_NON_DIRECTORY_FILE, FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0,
    FILE_SYNCHRONOUS_IO_NONALERT, FileRenameInformation, NtCreateFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    GENERIC_WRITE, HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError,
    STATUS_SUCCESS, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_NORMAL, FILE_DISPOSITION_INFO, FileDispositionInfo,
    GetVolumeInformationByHandleW, SYNCHRONIZE, SetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;

use super::super::publication::finish_publication;
use super::super::windows_security::{OwnerSecurity, account_sid};
use super::MasterKey;

/// Publishes the key without replacing a file in the validated destination directory.
///
/// # Errors
///
/// Returns an I/O error for invalid destinations, unsupported ACLs, or failed writes.
pub(super) fn write_private(
    directory: &Dir,
    destination: &Path,
    key: &MasterKey,
) -> io::Result<()> {
    let parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = destination.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let rename = RenameInformation::new(name)?;
    ensure_dir_identity(directory, parent)?;
    require_persistent_acls(directory)?;

    let security = OwnerSecurity::for_sid(&account_sid()?)?;
    let temporary = format!(".vault-key-{}.tmp", Uuid::new_v4());
    let mut file = create_private(directory, &temporary, &security)?;
    let published = (|| {
        ensure_dir_identity(directory, parent)?;
        file.write_all(key.as_ref())?;
        file.sync_all()?;
        ensure_dir_identity(directory, parent)?;
        rename.publish(&file)
    })();
    finish_publication(published, temporary, |_| delete_on_close(&file))
}

fn require_persistent_acls(directory: &Dir) -> io::Result<()> {
    let mut flags = 0;
    // SAFETY: The directory is open and the only output requested is a writable u32.
    let success = unsafe {
        GetVolumeInformationByHandleW(
            directory.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
            ptr::null_mut(),
            0,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    if flags & FILE_PERSISTENT_ACLS == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "export destination must support Windows ACLs",
        ));
    }
    Ok(())
}

fn create_private(directory: &Dir, name: &str, security: &OwnerSecurity) -> io::Result<File> {
    let mut wide_name: Vec<u16> = name.encode_utf16().collect();
    let length = u16::try_from(mem::size_of_val(wide_name.as_slice()))
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut object_name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: wide_name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: directory.as_raw_handle(),
        ObjectName: &mut object_name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: security.as_ptr().cast(),
        SecurityQualityOfService: ptr::null_mut(),
    };
    let mut handle = ptr::null_mut();
    let mut io_status = IO_STATUS_BLOCK::default();
    // SAFETY: The directory, name buffer and security descriptor remain live. The
    // handle and status are writable outputs and the operation is synchronous.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            GENERIC_WRITE | DELETE | SYNCHRONIZE,
            &attributes,
            &mut io_status,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            0,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    status_result(status)?;
    // SAFETY: A successful NtCreateFile transfers ownership of an open file handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

// FILE_RENAME_INFORMATION ends with a variable-length string. Windows filenames
// on ACL-capable filesystems fit in one component of up to 255 UTF-16 code units.
const MAX_FILENAME_LENGTH: usize = 255;

#[repr(C)]
struct RenameInformation {
    flags: FILE_RENAME_INFORMATION_0,
    root_directory: HANDLE,
    name_length: u32,
    name: [u16; MAX_FILENAME_LENGTH],
}

const _: () = assert!(
    mem::offset_of!(RenameInformation, name) == mem::offset_of!(FILE_RENAME_INFORMATION, FileName)
);

impl RenameInformation {
    fn new(name: &OsStr) -> io::Result<Self> {
        let encoded: Vec<u16> = name.encode_wide().collect();
        if encoded.is_empty()
            || encoded.len() > MAX_FILENAME_LENGTH
            || name
                .as_encoded_bytes()
                .iter()
                .any(|byte| b"\0\\/:*?\"<>|".contains(byte))
            || name.as_encoded_bytes().ends_with(b".")
            || name.as_encoded_bytes().ends_with(b" ")
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut info = Self {
            flags: FILE_RENAME_INFORMATION_0 { Flags: 0 },
            // A simple filename and a null root rename in the file's own directory.
            root_directory: ptr::null_mut(),
            name_length: mem::size_of_val(encoded.as_slice()) as u32,
            name: [0; MAX_FILENAME_LENGTH],
        };
        info.name[..encoded.len()].copy_from_slice(&encoded);
        Ok(info)
    }

    fn publish(&self, file: &File) -> io::Result<()> {
        let mut io_status = IO_STATUS_BLOCK::default();
        // SAFETY: The file is open with DELETE access. The repr(C) buffer matches
        // FILE_RENAME_INFORMATION and includes at least name_length trailing bytes.
        let status = unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut io_status,
                ptr::from_ref(self).cast(),
                mem::size_of::<Self>() as u32,
                FileRenameInformation,
            )
        };
        status_result(status)
    }
}

fn delete_on_close(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: The file handle is open and the disposition buffer is valid.
    let success = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            ptr::from_ref(&disposition).cast(),
            mem::size_of_val(&disposition) as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn status_result(status: NTSTATUS) -> io::Result<()> {
    if status == STATUS_SUCCESS {
        return Ok(());
    }
    // SAFETY: This conversion takes a scalar NTSTATUS and no pointers.
    let error = unsafe { RtlNtStatusToDosError(status) };
    Err(io::Error::from_raw_os_error(error as i32))
}

#[cfg(test)]
mod tests;
