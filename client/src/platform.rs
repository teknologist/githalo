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

/// Preserve trailing whitespace in Linux directory names entered as WSL paths.
pub fn repository_path_input(value: &str) -> &str {
    let path = value.trim_start();
    if crate::wsl::is_wsl_path(Path::new(path)) {
        path
    } else {
        path.trim_end()
    }
}

pub(crate) fn filesystem_path(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        // An existing verbatim UNC path already bypasses Win32 name normalization.
        if !matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimUNC(..))
        ) && let Some(wsl) = crate::wsl::parse_wsl_path(path)
        {
            return Cow::Owned(wsl.to_windows_unc(&wsl.linux_path));
        }
    }
    Cow::Borrowed(path)
}

/// Format paths for native Git. On Windows this also normalizes relative paths
/// to use forward slashes, which Linux Git expects in pathspecs.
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

/// Convert `path` into an argument suitable for a Git process scoped to `context_path`.
/// When `context_path` is a Windows WSL2 path, Windows drive paths (e.g. `C:\...`) and
/// same-distro UNC paths are mapped to POSIX paths inside that WSL2 distribution.
pub fn git_path_for<'a>(context_path: &Path, path: &'a Path) -> Cow<'a, OsStr> {
    #[cfg(windows)]
    {
        if let Some(distro) = crate::wsl::distro_for_path(context_path) {
            return Cow::Owned(crate::wsl::to_wsl_arg_path(distro, path));
        }
    }
    #[cfg(not(windows))]
    let _ = context_path;
    git_path(path)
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

/// Like [`git_location`], but also translates local Windows/WSL paths when the Git command
/// runs inside a WSL2 distribution determined by `context_path`.
pub fn git_location_for<'a>(context_path: &Path, value: &'a str) -> Cow<'a, OsStr> {
    #[cfg(windows)]
    {
        if let Some(distro) = crate::wsl::distro_for_path(context_path) {
            return Cow::Owned(crate::wsl::to_wsl_location(distro, value));
        }
    }
    #[cfg(not(windows))]
    let _ = context_path;
    git_location(value)
}

/// Map a filesystem path reported by a Git subprocess back into a host-accessible path.
/// For Windows WSL2 repositories, POSIX absolute paths (e.g. `/home/alice/repo`) are mapped
/// back to a verbatim UNC path in the same distribution.
pub fn resolve_git_output_path(context_path: &Path, raw: &OsStr) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        if let Some(wsl) = crate::wsl::parse_wsl_path(context_path) {
            return crate::wsl::from_wsl_output_path(&wsl, &raw.to_string_lossy());
        }
    }
    #[cfg(not(windows))]
    let _ = context_path;
    std::path::PathBuf::from(raw)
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
    if let Some(wsl) = crate::wsl::parse_wsl_path(path) {
        return crate::wsl::wsl_terminal_command(&wsl);
    }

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
            (
                r"\\wsl.localhost\Ubuntu\home\alice\repo",
                "//wsl.localhost/Ubuntu/home/alice/repo",
            ),
            (r"\\?\UNC\wsl$\Debian\srv\app", "//wsl$/Debian/srv/app"),
            (r"src\main.rs", "src/main.rs"),
        ] {
            assert_eq!(&*git_path(Path::new(input)), OsStr::new(expected));
        }

        let wsl_ctx = Path::new(r"\\wsl.localhost\Ubuntu\home\alice\repo");
        assert_eq!(
            &*filesystem_path(Path::new(r"\\wsl.localhost\Ubuntu\home\alice\repo ")),
            Path::new(r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\repo ")
        );
        assert_eq!(
            &*git_path_for(wsl_ctx, wsl_ctx),
            OsStr::new("/home/alice/repo")
        );
        assert_eq!(
            &*git_path_for(wsl_ctx, Path::new(r"D:\shared\patch.diff")),
            OsStr::new("/mnt/d/shared/patch.diff")
        );
        assert_eq!(
            resolve_git_output_path(wsl_ctx, OsStr::new("/home/alice/repo/.git")),
            std::path::PathBuf::from(r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\repo\.git")
        );
    }
}
