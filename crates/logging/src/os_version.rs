//! Platform version lookup for diagnostics.

/// Returns the macOS product version when available.
#[cfg(target_os = "macos")]
pub fn os_version() -> Option<String> {
    use nix::libc;
    use std::{ffi::CStr, ptr};

    let mut buffer = [0u8; 32];
    let mut size = buffer.len();
    // SAFETY: The output buffer and its size are writable, and the null input requests a read.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    let version = CStr::from_bytes_with_nul(buffer.get(..size)?).ok()?;
    Some(version.to_str().ok()?.to_owned())
}

/// Returns the numeric kernel release when available.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn os_version() -> Option<String> {
    let name = nix::sys::utsname::uname().ok()?;
    // Kernel release suffixes may be supplied by local builders. Keep the version number.
    let version = name
        .release()
        .to_str()?
        .split(|character: char| !character.is_ascii_digit() && character != '.')
        .next()?;
    (!version.is_empty()).then(|| version.to_owned())
}

/// Returns the Windows version and build number when available.
#[cfg(windows)]
pub fn os_version() -> Option<String> {
    use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(std::mem::size_of::<OSVERSIONINFOW>()).ok()?,
        ..Default::default()
    };
    // SAFETY: The initialized structure has the documented size and is writable for this call.
    if unsafe { RtlGetVersion(&mut info) } != 0 {
        return None;
    }
    Some(format!(
        "{}.{}.{}",
        info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
    ))
}

/// Returns no version on this platform.
#[cfg(not(any(unix, windows)))]
pub fn os_version() -> Option<String> {
    None
}
