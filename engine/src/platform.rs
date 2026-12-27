//! What differs between macOS, Windows and Linux, in one place.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The folder under `runtime/bin/<part>/` that the fetch scripts fill on this computer.
pub fn runtime_folder() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("mac-arm64")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("win-x64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x64")
    } else {
        None
    }
}

/// The user's own folder.
pub fn home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Where programs keep their own data for this user.
pub fn data_folder() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Application Support"))
    } else if cfg!(windows) {
        var("LOCALAPPDATA").or_else(|| home().map(|h| h.join("AppData").join("Local")))
    } else {
        var("XDG_DATA_HOME").or_else(|| home().map(|h| h.join(".local/share")))
    }
}

/// Open a file or a web address with the program the user has for it. `false` when nothing could.
pub fn open(what: impl AsRef<OsStr>) -> bool {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    match Command::new(program).arg(what).status() {
        // Explorer reports 1 even when it opened the file.
        Ok(s) => s.success() || cfg!(windows),
        Err(_) => false,
    }
}

/// Show a file in Finder or File Explorer; on Linux, open its folder.
pub fn reveal(file: &Path) -> bool {
    let file = std::path::absolute(file).unwrap_or_else(|_| file.to_owned());
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-R")
            .arg(&file)
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer reads its command line itself and wants the quotes just here.
        Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", file.display()))
            .status()
            .is_ok()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        file.parent().is_some_and(open)
    }
}
