//! "Install `githalo` command" support (macOS): a tiny shell script in `/usr/local/bin`
//! that opens a folder in GitHalo via Launch Services.

use std::path::{Path, PathBuf};

/// Where the command is installed; on the default PATH of every macOS shell.
pub(super) const CLI_TARGET: &str = "/usr/local/bin/githalo";

/// Marker so we only ever overwrite a script we wrote ourselves.
const MARKER: &str = "# githalo-cli v1";

/// Opens by bundle id so the command keeps working if the app is moved or renamed.
pub(super) fn cli_script() -> String {
    format!(
        "#!/bin/sh\n{MARKER}\n# Open a folder (default: current directory) as a repository in GitHalo.\n\
         exec open -b dev.githalo.app \"$(realpath \"${{1:-.}}\")\"\n"
    )
}

/// `Some(true)` = our script is installed, `Some(false)` = another file uses the name, `None` = absent.
pub(super) fn cli_install_state(target: &Path) -> Option<bool> {
    let existing = std::fs::read_to_string(target).ok();
    match existing {
        Some(text) => Some(text.contains(MARKER)),
        None => target.exists().then_some(false),
    }
}

/// Installs the script, asking for administrator rights only when the directory is not writable.
pub(super) fn install_cli(target: &Path) -> Result<PathBuf, String> {
    if cli_install_state(target) == Some(false) {
        return Err(format!(
            "{} already exists and was not created by GitHalo; remove it first",
            target.display()
        ));
    }
    let script = cli_script();
    match write_script(target, &script) {
        Ok(()) => return Ok(target.to_path_buf()),
        Err(err) if err.kind() != std::io::ErrorKind::PermissionDenied => {
            return Err(err.to_string());
        }
        Err(_) => {}
    }
    install_with_admin(target, &script)?;
    Ok(target.to_path_buf())
}

fn write_script(target: &Path, script: &str) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(target, script)?;
    std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o755))
}

fn install_with_admin(target: &Path, script: &str) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("githalo-cli-{}", std::process::id()));
    std::fs::write(&tmp, script).map_err(|e| e.to_string())?;
    let dir = target.parent().unwrap_or(Path::new("/usr/local/bin"));
    let shell = format!(
        "mkdir -p {} && install -m 755 {} {}",
        sh_quote(dir),
        sh_quote(&tmp),
        sh_quote(target)
    );
    let apple_script = format!(
        "do shell script \"{}\" with administrator privileges",
        shell.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let output = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(apple_script)
        .output()
        .map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&tmp);
    let output = output?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("-128") {
            Err("Cancelled".to_owned())
        } else {
            Err(stderr.trim().to_owned())
        }
    }
}

fn sh_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_into_writable_dir_and_refuses_foreign_files() {
        let dir = std::env::temp_dir().join(format!("githalo-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("bin").join("githalo");
        assert_eq!(cli_install_state(&target), None);
        install_cli(&target).unwrap();
        assert_eq!(cli_install_state(&target), Some(true));
        // Reinstalling over our own script is fine.
        install_cli(&target).unwrap();
        // Never clobber an unrelated program that happens to be called `githalo`.
        std::fs::write(&target, "#!/bin/sh\necho other\n").unwrap();
        assert_eq!(cli_install_state(&target), Some(false));
        assert!(install_cli(&target).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
