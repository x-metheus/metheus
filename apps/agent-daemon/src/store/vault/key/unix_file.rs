use std::fs::{File, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use cap_std::fs::Dir;
use metheus_credential_files::ensure_dir_identity;
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use uuid::Uuid;

use super::MasterKey;
use super::publication::finish_publication;

pub(super) const KEY_MODE: u32 = 0o600;

pub(super) fn write_private(
    directory: &Dir,
    destination: &Path,
    key: &MasterKey,
) -> io::Result<()> {
    publish(directory, destination, key, |name| {
        remove_staging(directory, name)
    })
}

fn publish(
    directory: &Dir,
    destination: &Path,
    key: &MasterKey,
    remove_staging: impl FnOnce(&str) -> io::Result<()>,
) -> io::Result<()> {
    let parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = destination.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    ensure_dir_identity(directory, parent)?;

    let temporary = format!(".vault-key-{}.tmp", Uuid::new_v4());
    let fd = fs::openat(
        directory,
        temporary.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    let mut file = File::from(fd);
    let prepared = (|| {
        #[cfg(target_os = "macos")]
        macos::remove_inherited_acl(&file)?;
        file.set_permissions(Permissions::from_mode(KEY_MODE))?;
        file.write_all(key.as_ref())?;
        file.sync_all()?;
        ensure_dir_identity(directory, parent)
    })();
    if let Err(error) = prepared {
        return finish_publication(Err(error), temporary, remove_staging);
    }

    let published = fs::renameat_with(
        directory,
        temporary.as_str(),
        directory,
        name,
        RenameFlags::NOREPLACE,
    );
    let result = finish_publication(
        published.map_err(io::Error::from),
        temporary,
        remove_staging,
    );
    #[cfg(target_os = "linux")]
    if published == Err(Errno::EXIST)
        && result
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::AlreadyExists)
    {
        // The caller opens and syncs the winner before using it for any ciphertext.
        return Ok(());
    }
    result?;

    #[cfg(target_os = "macos")]
    fs::fsync(directory)?;
    Ok(())
}

fn remove_staging(directory: &Dir, name: &str) -> io::Result<()> {
    match fs::unlinkat(directory, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd as _;
    use std::ptr::NonNull;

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

    pub(super) fn remove_inherited_acl(file: &File) -> io::Result<()> {
        const ACL_TYPE_EXTENDED: libc::c_uint = 0x100;

        // The creation mode does not remove a macOS ACL inherited from the parent.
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
}

#[cfg(test)]
mod tests;
