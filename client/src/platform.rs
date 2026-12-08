use std::borrow::Cow;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

pub(crate) fn background_command(program: impl AsRef<OsStr>) -> Command {
    let command = Command::new(program);
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        let mut command = command;
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    command
}

/// Keep native canonical paths for filesystem identity. Git and its bundled
/// POSIX shell expect drive or UNC paths, including in environment variables.
pub fn git_path(path: &Path) -> Cow<'_, OsStr> {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        Cow::Owned(OsString::from_wide(&external_path(path, b'/')))
    }
    #[cfg(not(windows))]
    {
        Cow::Borrowed(path.as_os_str())
    }
}

/// A remote can be a local Windows directory or an opaque URL. Only Windows
/// verbatim paths need translating when passed as a Git remote.
pub fn git_location(value: &str) -> Cow<'_, OsStr> {
    #[cfg(windows)]
    if value.starts_with(r"\\?\") {
        return git_path(Path::new(value));
    }
    Cow::Borrowed(OsStr::new(value))
}

#[cfg(windows)]
fn external_path(path: &Path, separator: u8) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    let prefix = match path.components().next() {
        Some(Component::Prefix(prefix)) => Some(prefix.kind()),
        _ => None,
    };
    let (skip, start) = match prefix {
        Some(Prefix::VerbatimDisk(_)) => (4, ""),
        Some(Prefix::VerbatimUNC(_, _)) => (8, "//"),
        _ => (0, ""),
    };
    start
        .encode_utf16()
        .chain(path.as_os_str().encode_wide().skip(skip))
        .map(|unit| {
            if unit == u16::from(b'\\') || unit == u16::from(b'/') {
                separator.into()
            } else {
                unit
            }
        })
        .collect()
}

#[cfg(windows)]
pub(crate) fn is_directory_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    let mask = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_attributes() & mask == mask
}

/// Windows directory junctions have a directory attribute even when they redirect
/// traversal into another volume or back into an ancestor.
pub(crate) fn can_descend(entry: &std::fs::DirEntry, ty: std::fs::FileType) -> bool {
    if !ty.is_dir() || ty.is_symlink() {
        return false;
    }
    #[cfg(windows)]
    return entry.metadata().is_ok_and(|meta| !is_directory_link(&meta));
    #[cfg(not(windows))]
    {
        let _ = entry;
        true
    }
}

#[cfg(windows)]
pub(crate) fn file_id(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    use std::mem::MaybeUninit;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
    let mut info = MaybeUninit::uninit();
    // The handle is borrowed from the live File. Win32 initializes info on success.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((info.dwVolumeSerialNumber.into(), index))
}

#[cfg(windows)]
pub(crate) fn ui_language() -> Option<crate::i18n::Locale> {
    use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
    // The low ten bits of a LANGID identify the language across its regions.
    let language = unsafe { GetUserDefaultUILanguage() };
    match language & 0x03ff {
        0 => None,
        0x04 => Some(crate::i18n::Locale::ZhCn),
        _ => Some(crate::i18n::Locale::EnUs),
    }
}

#[cfg(windows)]
pub fn open_file(path: &Path) -> Result<(), String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let mut filename = external_path(path, b'\\');
    filename.push(0);
    // The file is a single UTF-16 argument to the registered Windows handler.
    let code = unsafe {
        ShellExecuteW(
            null_mut(),
            windows_sys::w!("open"),
            filename.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(code as i32).to_string())
    }
}

#[cfg(windows)]
pub fn shell_path(path: &Path) -> std::path::PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    OsString::from_wide(&external_path(path, b'\\')).into()
}

#[cfg(windows)]
fn terminal_command(path: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE;

    let mut command = Command::new("cmd.exe");
    // Pass the worktree as process metadata, never as shell source. In particular,
    // %, !, & and ^ in a directory name must not be expanded or interpreted.
    command
        .creation_flags(CREATE_NEW_CONSOLE)
        .current_dir(shell_path(path))
        .args(["/d", "/v:off"]);
    command
}

#[cfg(windows)]
pub fn open_terminal(path: &Path) -> Result<(), String> {
    terminal_command(path).spawn().map(|_| ()).map_err(|err| {
        format!(
            "{} ({err})",
            crate::i18n::tr("无法打开终端", "Failed to launch terminal")
        )
    })
}

pub fn display_path(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    if matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if p.kind().is_verbatim())
    {
        return Cow::Owned(shell_path(path));
    }
    Cow::Borrowed(path)
}

pub(crate) fn root_error(path: &Path, reason: String) -> String {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        if display_path(path).as_os_str().encode_wide().count() >= 260
            && (reason.contains("Filename too long")
                || reason.contains("File exists")
                || reason.contains("too big"))
        {
            return if crate::i18n::is_zh() {
                format!(
                    "{reason}。当前 Git 无法将这个长路径用作仓库根目录。请选择更靠近盘符的仓库目录。"
                )
            } else {
                format!(
                    "{reason}. Git cannot use this long path as a repository root. Choose a repository folder closer to the drive root."
                )
            };
        }
    }
    let _ = path;
    reason
}

#[cfg(windows)]
pub fn show_startup_error(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let text: Vec<_> = message.encode_utf16().chain(Some(0)).collect();
    // A GUI subsystem executable launched from Explorer has no visible stderr.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            windows_sys::w!("GitHalo"),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn terminal_starts_in_worktree_without_interpreting_directory_name() {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        let temp = tempfile::tempdir().unwrap();
        for name in ["研发 & O'Brien [工作树]", "repo&echo", "repo%PATH%!^()"] {
            let root = temp.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("terminal-marker.txt"), b"test").unwrap();
            let output = terminal_command(&root.canonicalize().unwrap())
                .creation_flags(CREATE_NO_WINDOW)
                .args([
                    "/c",
                    "if exist terminal-marker.txt (exit /b 0) else (exit /b 1)",
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "terminal did not open in {name}");
        }
    }

    #[test]
    fn git_receives_dos_and_unc_paths_without_losing_characters() {
        for (input, expected) in [
            (r"\\?\D:\工作 树\file", "D:/工作 树/file"),
            (r"\\?\UNC\server\share\repo", "//server/share/repo"),
            (r"\\server\share\repo", "//server/share/repo"),
            (r"src\main.rs", "src/main.rs"),
        ] {
            assert_eq!(&*git_path(Path::new(input)), OsStr::new(expected));
        }
    }
}
