//! What this machine is, read from the system: its OS version, its model
//! where the system names one, and how much memory it has. Nothing here
//! names the machine or its owner (no hostname, serial or address).

use super::Device;

/// The OS version (`15.2`, `ubuntu 24.04`), or `unknown`.
pub(super) fn os_version() -> Device {
    Device::new(&os_version_text().unwrap_or_else(|| "unknown".to_owned()))
}

/// Installed memory in whole gigabytes, or 0 where it cannot be read.
pub(super) fn ram_gb() -> u32 {
    let bytes = ram_bytes().unwrap_or(0);
    u32::try_from((bytes + (1 << 29)) >> 30).unwrap_or(0)
}

/// The computer's model identifier (`Mac14,7`), on systems that have one.
pub(super) fn model() -> Option<Device> {
    model_text().map(|model| Device::new(&model))
}

#[cfg(target_os = "macos")]
fn sysctl(name: &std::ffi::CStr) -> Option<Vec<u8>> {
    let mut len = 0usize;
    // SAFETY: a null buffer asks only for the value's length.
    let sized = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if sized != 0 || len == 0 {
        return None;
    }
    let mut value = vec![0u8; len];
    // SAFETY: `value` is `len` bytes, and `len` is updated to what was written.
    let read = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (read == 0).then(|| {
        value.truncate(len);
        value
    })
}

#[cfg(target_os = "macos")]
fn sysctl_text(name: &std::ffi::CStr) -> Option<String> {
    let value = sysctl(name)?;
    let text = value.split(|byte| *byte == 0).next()?;
    Some(String::from_utf8_lossy(text).into_owned())
}

#[cfg(target_os = "macos")]
fn os_version_text() -> Option<String> {
    sysctl_text(c"kern.osproductversion")
}

#[cfg(target_os = "macos")]
fn ram_bytes() -> Option<u64> {
    let value = sysctl(c"hw.memsize")?;
    Some(u64::from_ne_bytes(value.get(..8)?.try_into().ok()?))
}

#[cfg(target_os = "macos")]
fn model_text() -> Option<String> {
    sysctl_text(c"hw.model")
}

#[cfg(target_os = "linux")]
fn os_version_text() -> Option<String> {
    let release = std::fs::read_to_string("/etc/os-release").ok()?;
    let field = |key: &str| {
        release
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .map(|value| value.trim_matches('"').to_owned())
    };
    Some(format!(
        "{} {}",
        field("ID=")?,
        field("VERSION_ID=").unwrap_or_default()
    ))
}

#[cfg(target_os = "linux")]
fn ram_bytes() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kib: u64 = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()?;
    Some(kib * 1024)
}

#[cfg(target_os = "linux")]
fn model_text() -> Option<String> {
    None
}

// Windows needs Win32 calls nothing here links yet: it reports its cores and
// display, and neither its version nor its memory.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn os_version_text() -> Option<String> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn ram_bytes() -> Option<u64> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn model_text() -> Option<String> {
    None
}
