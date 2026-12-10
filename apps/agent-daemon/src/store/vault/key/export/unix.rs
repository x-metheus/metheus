use std::ffi::c_void;
use std::fs::{File, Permissions};
use std::io::{self, Write as _};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::ptr::NonNull;

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions, OpenOptionsExt};
use metheus_credential_files::ensure_dir_identity;
use rustix::fs::{RenameFlags, fsync, renameat_with};
use uuid::Uuid;

use super::MasterKey;

pub(super) fn write_private(
    directory: &Dir,
    destination: &Path,
    key: &MasterKey,
) -> io::Result<()> {
    let parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = destination.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    ensure_dir_identity(directory, parent)?;
    let temporary = format!(".vault-key-{}.tmp", Uuid::new_v4());
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .follow(FollowSymlinks::No)
        .mode(0o600);
    let mut file = directory.open_with(&temporary, &options)?.into_std();
    let published = (|| {
        // The creation mode does not remove a macOS ACL inherited from the parent.
        remove_inherited_acl(&file)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        file.write_all(key.as_ref())?;
        file.sync_all()?;
        ensure_dir_identity(directory, parent)?;
        renameat_with(
            directory,
            temporary.as_str(),
            directory,
            name,
            RenameFlags::NOREPLACE,
        )?;
        Ok::<_, io::Error>(())
    })();
    if published.is_err() {
        let _ = directory.remove_file(&temporary);
    }
    published?;
    fsync(directory)?;
    Ok(())
}

unsafe extern "C" {
    fn acl_init(count: libc::c_int) -> *mut c_void;
    fn acl_set_fd_np(fd: libc::c_int, acl: *mut c_void, acl_type: libc::c_uint) -> libc::c_int;
    fn acl_free(acl: *mut c_void) -> libc::c_int;
}

struct Acl(NonNull<c_void>);

impl Drop for Acl {
    fn drop(&mut self) {
        // SAFETY: This is the sole release of the ACL allocated by acl_init.
        unsafe { acl_free(self.0.as_ptr()) };
    }
}

fn remove_inherited_acl(file: &File) -> io::Result<()> {
    const ACL_TYPE_EXTENDED: libc::c_uint = 0x100;

    // SAFETY: Zero requests an empty ACL. The function returns an owned handle or null.
    let acl = unsafe { acl_init(0) };
    let acl = Acl(NonNull::new(acl).ok_or_else(io::Error::last_os_error)?);
    // SAFETY: The open file and allocated ACL remain valid for the duration of this call.
    let result = unsafe { acl_set_fd_np(file.as_raw_fd(), acl.0.as_ptr(), ACL_TYPE_EXTENDED) };
    match (result != 0).then(io::Error::last_os_error) {
        // A filesystem without ACL support cannot inherit an ACL.
        Some(error) if error.kind() != io::ErrorKind::Unsupported => Err(error),
        _ => Ok(()),
    }
}
