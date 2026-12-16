//! Installing the `mirage` command: a link to the app's own executable, which runs as the CLI
//! (`mirage_cli::wants_cli`). A link rather than a copy, so the command is always the app's
//! version and moves with its updates. Where it goes ([`link`]) is the platform's:
//!
//! - macOS: `/usr/local/bin/mirage`, a symlink. The folder is on a Mac's default `PATH`
//!   (`/etc/paths`); it may not exist on Apple silicon and usually needs an administrator, so when
//!   Mirage can't write it, it asks macOS for one.
//! - Linux: `~/.local/bin/mirage`, a symlink. The XDG folder for a user's own programs, which the
//!   default profile of most distributions puts on `PATH` once it exists; no administrator.
//! - Windows: `%LOCALAPPDATA%\Microsoft\WindowsApps\mirage.cmd`, a shim, since a symlink there
//!   needs Developer Mode. The folder is on every user's `PATH` from the start. The shim can't name
//!   the program `mirage`, so it sets `MIRAGE_AS_COMMAND` ([`mirage_cli::COMMAND_VAR`]) instead.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::shellenv::which;

/// Where the command goes on this platform.
pub fn link() -> PathBuf {
    if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join("AppData").join("Local"));
        local.join("Microsoft").join("WindowsApps").join("mirage.cmd")
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/usr/local/bin/mirage")
    } else {
        std::env::home_dir().unwrap_or_default().join(".local/bin/mirage")
    }
}

/// What a terminal runs for `mirage` while [`link`] is installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Runs {
    ThisApp,
    Other(PathBuf),
    Nothing,
}

/// What [`link`] is now, as Settings shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliStatus {
    /// The link points at this app. `runs` is what a terminal runs for `mirage`: this app, another
    /// `mirage` earlier on the shell's `PATH`, or nothing when the link's folder isn't on it.
    Installed { runs: Runs },
    /// No link. `other` is a `mirage` elsewhere on the `PATH` (a `cargo install`).
    Missing { other: Option<PathBuf> },
    /// The link points at another Mirage (an older copy, or one since deleted): ours to replace.
    OtherMirage(PathBuf),
    /// Something Mirage didn't put there; it's left alone.
    Foreign,
}

impl CliStatus {
    /// Whether Install would do something (and is allowed to).
    pub fn can_install(&self) -> bool {
        matches!(self, CliStatus::Missing { .. } | CliStatus::OtherMirage(_))
    }

    pub fn can_uninstall(&self) -> bool {
        matches!(self, CliStatus::Installed { .. } | CliStatus::OtherMirage(_))
    }

    /// The line under the setting.
    pub fn detail(&self) -> String {
        let link = link();
        let link = link.display();
        match self {
            CliStatus::Installed { runs: Runs::ThisApp } => format!("mirage in a terminal runs this app ({link})."),
            CliStatus::Installed { runs: Runs::Other(p) } => format!("Installed at {link}, but {} comes first on your PATH, so a terminal runs that one.", p.display()),
            CliStatus::Installed { runs: Runs::Nothing } => format!("Installed at {link}, but your shell's PATH leaves that folder out, so a terminal doesn't find it."),
            CliStatus::Missing { other: Some(p) } => format!("mirage in a terminal is {}, not this app. Install adds {link}, a link to this app.", p.display()),
            CliStatus::Missing { other: None } => format!("Adds {link}, a link to this app, so mirage works in a terminal. Until then, copied commands use the app's full path."),
            CliStatus::OtherMirage(t) => format!("{link} points at another copy of Mirage ({}). Install points it here.", t.display()),
            CliStatus::Foreign => format!("{link} is another program, so Mirage leaves it alone."),
        }
    }
}

/// Whether `target` (what a link points to) is a Mirage executable: one Mirage put there.
fn is_mirage(target: &Path) -> bool {
    target.file_stem().is_some_and(|n| n == "mirage-app")
}

/// The first line of every shim Mirage writes on Windows, which tells its shims from anyone else's.
const SHIM_MARK: &str = "@rem mirage: runs Mirage's executable as the mirage command";

/// A Windows shim that runs `exe` (written by [`install`] on Windows only). `%` is doubled, since a batch file expands it even in quotes.
#[cfg_attr(unix, allow(dead_code))]
fn shim(exe: &Path) -> String {
    let exe = exe.display().to_string().replace('%', "%%");
    format!("{SHIM_MARK}\r\n@setlocal\r\n@set {}=1\r\n@\"{exe}\" %*\r\n", mirage_cli::COMMAND_VAR)
}

/// What a link points at: a symlink's target, or the executable a Mirage shim runs. Not found
/// when there's nothing there; `InvalidInput` for a file that is neither (someone's own program).
fn target(link: &Path) -> std::io::Result<PathBuf> {
    if cfg!(windows) {
        let text = std::fs::read_to_string(link).map_err(|e| if e.kind() == ErrorKind::NotFound { e } else { ErrorKind::InvalidInput.into() })?;
        let exe = text.starts_with(SHIM_MARK).then(|| text.lines().find_map(|l| l.strip_prefix("@\"")?.strip_suffix("\" %*"))).flatten();
        return exe.map(|e| PathBuf::from(e.replace("%%", "%"))).ok_or_else(|| ErrorKind::InvalidInput.into());
    }
    std::fs::read_link(link)
}

/// Whether running `program` (a `mirage` found on `PATH`) runs the app at `exe`: it is `exe`, or
/// a link to it.
pub fn runs(program: &Path, exe: &Path) -> bool {
    let exe = exe.canonicalize().ok();
    program.canonicalize().ok() == exe || target(program).is_ok_and(|t| t.canonicalize().ok() == exe)
}

/// What `link` is, for the app at `exe`, with `env`'s `PATH` for what a terminal would run.
pub fn status(link: &Path, exe: &Path, env: &HashMap<String, String>) -> CliStatus {
    let on_path = which("mirage", env);
    match target(link) {
        Ok(_) if runs(link, exe) => CliStatus::Installed {
            runs: match on_path {
                Some(p) if runs(&p, exe) => Runs::ThisApp,
                Some(p) => Runs::Other(p),
                None => Runs::Nothing,
            },
        },
        Ok(target) if is_mirage(&target) => CliStatus::OtherMirage(target),
        Ok(_) => CliStatus::Foreign,
        Err(e) if e.kind() == ErrorKind::NotFound => CliStatus::Missing { other: on_path },
        // Exists but isn't a link (InvalidInput): someone's own program.
        Err(_) => CliStatus::Foreign,
    }
}

/// Why installing or removing didn't happen.
#[derive(Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The folder isn't writable by this user; [`install_as_admin`] can do it (macOS).
    NeedsAdmin,
    /// Not Mirage's to change, or there's nothing to do.
    Refused(String),
    Failed(String),
}

/// Why Mirage can't link to `exe` at all: an executable that lives only while the app runs would
/// leave a link to nowhere. macOS runs a downloaded app opened where it landed from a temporary
/// copy (App Translocation), and an AppImage runs from a mount under `/tmp/.mount_…` that goes
/// when it quits.
pub fn unlinkable(exe: &Path) -> Option<String> {
    let exe = exe.to_string_lossy();
    if exe.contains("/AppTranslocation/") {
        return Some("Move Mirage to Applications and open it from there first: macOS is running it from a temporary copy.".into());
    }
    exe.contains("/.mount_").then(|| "An AppImage runs from a folder that goes when it quits, so a link to it would break: install Mirage's .deb or tarball for the command, or run the AppImage with its arguments (Mirage.AppImage claude …).".into())
}

/// Points `link` at `exe` as this user: a new link, or one that pointed at another Mirage.
pub fn install(link: &Path, exe: &Path, env: &HashMap<String, String>) -> Result<(), LinkError> {
    if let Some(why) = unlinkable(exe) {
        return Err(LinkError::Refused(why));
    }
    if !status(link, exe, env).can_install() {
        return Err(LinkError::Refused(format!("{} is already set up, or isn't Mirage's to change.", link.display())));
    }
    let dir = link.parent().ok_or_else(|| LinkError::Failed(format!("{} has no folder", link.display())))?;
    let io = |e: std::io::Error| if e.kind() == ErrorKind::PermissionDenied { LinkError::NeedsAdmin } else { LinkError::Failed(format!("{}: {e}", link.display())) };
    std::fs::create_dir_all(dir).map_err(io)?;
    // Made beside it and renamed over it, so a link to an older Mirage is swapped in one step.
    let temp = dir.join(format!(".mirage-link-{}", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    #[cfg(unix)]
    std::os::unix::fs::symlink(exe, &temp).map_err(io)?;
    #[cfg(not(unix))]
    std::fs::write(&temp, shim(exe)).map_err(io)?;
    std::fs::rename(&temp, link).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        io(e)
    })
}

/// Removes `link` as this user, if it's a link to a Mirage.
pub fn uninstall(link: &Path, exe: &Path, env: &HashMap<String, String>) -> Result<(), LinkError> {
    if !status(link, exe, env).can_uninstall() {
        return Err(LinkError::Refused(format!("{} isn't a link Mirage made.", link.display())));
    }
    std::fs::remove_file(link).map_err(|e| if e.kind() == ErrorKind::PermissionDenied { LinkError::NeedsAdmin } else { LinkError::Failed(format!("{}: {e}", link.display())) })
}

/// [`install`] through an administrator, after the plain attempt came back `NeedsAdmin`. Only
/// macOS asks; elsewhere the link's folder is the user's own, so a refusal is the answer.
pub fn install_as_admin(link: &Path, exe: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return admin::run("Mirage wants to install the mirage command.", admin::INSTALL_SCRIPT, &[&exe.to_string_lossy(), &link.to_string_lossy()]);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = exe;
        Err(format!("can't write {}", link.parent().unwrap_or(link).display()))
    }
}

/// [`uninstall`] through an administrator (macOS). Checked again as root: only a link to a Mirage goes.
pub fn uninstall_as_admin(link: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return admin::run("Mirage wants to remove the mirage command.", admin::UNINSTALL_SCRIPT, &[&link.to_string_lossy()]);
    #[cfg(not(target_os = "macos"))]
    Err(format!("can't remove {}", link.display()))
}

/// macOS's password dialog, for a `/usr/local/bin` only root can write.
#[cfg(target_os = "macos")]
mod admin {
    use std::process::Command;

    /// Runs `script` (a `sh` script, its arguments `$1`, `$2`, …) as an administrator, through the
    /// password dialog macOS shows for `do shell script … with administrator privileges`. The
    /// arguments go through `osascript`'s argv and AppleScript's `quoted form of`, never spliced.
    pub fn run(prompt: &str, script: &str, args: &[&str]) -> Result<(), String> {
        let out = osascript(&format!("with prompt \"{}\" with administrator privileges", applescript_escape(prompt)), script, args).map_err(|e| format!("can't ask for an administrator: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        // -128 is the user pressing Cancel.
        Err(if err.contains("-128") { "Cancelled.".into() } else { format!("couldn't: {}", err.trim()) })
    }

    /// Runs `script` with `args` through `do shell script … {options}`.
    pub fn osascript(options: &str, script: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
        let quoted = (1..=args.len()).map(|i| format!(" & \" \" & quoted form of item {i} of argv")).collect::<String>();
        let line = format!("do shell script \"/bin/sh -c \" & quoted form of \"{}\" & \" mirage\"{quoted} {options}", applescript_escape(script));
        Command::new("/usr/bin/osascript").args(["-e", "on run argv", "-e", &line, "-e", "end run"]).args(args).output()
    }

    fn applescript_escape(s: &str) -> String {
        s.replace('\\', "\\\\").replace('"', "\\\"")
    }

    /// The scripts root runs: `$1` the executable and `$2` the link; `$1` the link. Each checks again,
    /// as root, that the link is missing or a link to a Mirage: something may have landed there while
    /// the password dialog was open.
    pub const INSTALL_SCRIPT: &str =
        r#"if [ -e "$2" ] || [ -L "$2" ]; then case "$(readlink "$2")" in */mirage-app) ;; *) echo "not Mirage's link" >&2; exit 1;; esac; fi; mkdir -p "$(dirname "$2")" && ln -sfn "$1" "$2""#;
    pub const UNINSTALL_SCRIPT: &str = r#"case "$(readlink "$1")" in */mirage-app) rm -f "$1";; *) echo "not Mirage's link" >&2; exit 1;; esac"#;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for the app's executable inside a bundle folder called `name`.
    fn exe(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name).join(if cfg!(windows) { "mirage-app.exe" } else { "mirage-app" });
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        make_program(&p);
        p
    }

    fn make_program(p: &Path) {
        std::fs::write(p, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// The command's file in `bin`: `mirage`, or on Windows the shim `mirage.cmd`.
    fn command(bin: &Path) -> PathBuf {
        bin.join(if cfg!(windows) { "mirage.cmd" } else { "mirage" })
    }

    /// A link at `link` to `exe`, as some earlier Mirage would have left it.
    fn old_link(exe: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(exe, link).unwrap();
        #[cfg(not(unix))]
        std::fs::write(link, shim(exe)).unwrap();
    }

    fn path_env(dirs: &[&Path]) -> HashMap<String, String> {
        HashMap::from([("PATH".to_owned(), std::env::join_paths(dirs).unwrap().to_string_lossy().into_owned())])
    }

    #[test]
    fn installs_replaces_another_mirage_and_uninstalls() {
        let root = tempfile::tempdir().unwrap();
        let app = exe(root.path(), "Mirage.app");
        let old = exe(root.path(), "Old Mirage.app");
        let bin = root.path().join("usr/local/bin");
        let link = command(&bin);
        let env = path_env(&[&bin]);
        assert_eq!(status(&link, &app, &env), CliStatus::Missing { other: None });
        install(&link, &app, &env).unwrap();
        assert_eq!(status(&link, &app, &env), CliStatus::Installed { runs: Runs::ThisApp }, "made the missing folder too");
        assert_eq!(status(&link, &app, &path_env(&[Path::new("/nowhere")])), CliStatus::Installed { runs: Runs::Nothing });
        assert_eq!(install(&link, &app, &env), Err(LinkError::Refused(format!("{} is already set up, or isn't Mirage's to change.", link.display()))));
        std::fs::remove_file(&link).unwrap();
        old_link(&old, &link);
        assert_eq!(status(&link, &app, &env), CliStatus::OtherMirage(old.clone()));
        install(&link, &app, &env).unwrap();
        assert_eq!(target(&link).unwrap(), app);
        uninstall(&link, &app, &env).unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err());
    }

    #[test]
    fn leaves_someone_elses_mirage_alone() {
        let root = tempfile::tempdir().unwrap();
        let app = exe(root.path(), "Mirage.app");
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let link = command(&bin);
        std::fs::write(&link, "#!/bin/sh\n").unwrap();
        let env = path_env(&[&bin]);
        assert_eq!(status(&link, &app, &env), CliStatus::Foreign);
        assert!(matches!(install(&link, &app, &env), Err(LinkError::Refused(_))));
        assert!(matches!(uninstall(&link, &app, &env), Err(LinkError::Refused(_))));
        #[cfg(unix)]
        {
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink("/usr/bin/true", &link).unwrap();
            assert_eq!(status(&link, &app, &env), CliStatus::Foreign, "a link to some other program");
        }
    }

    #[test]
    fn says_when_another_mirage_runs_first() {
        let root = tempfile::tempdir().unwrap();
        let app = exe(root.path(), "Mirage.app");
        let cargo = root.path().join("cargo/bin");
        std::fs::create_dir_all(&cargo).unwrap();
        let theirs = cargo.join(if cfg!(windows) { "mirage.exe" } else { "mirage" });
        make_program(&theirs);
        let bin = root.path().join("local/bin");
        let link = command(&bin);
        let env = path_env(&[&cargo, &bin]);
        assert_eq!(status(&link, &app, &env), CliStatus::Missing { other: Some(theirs.clone()) });
        install(&link, &app, &env).unwrap();
        assert_eq!(status(&link, &app, &env), CliStatus::Installed { runs: Runs::Other(theirs) });
        assert_eq!(status(&link, &app, &path_env(&[&bin, &cargo])), CliStatus::Installed { runs: Runs::ThisApp });
    }

    #[test]
    #[cfg(unix)]
    fn a_folder_it_cant_write_needs_an_administrator() {
        let _turn = crate::backend::one_at_a_time();
        use std::os::unix::fs::PermissionsExt;
        // Root writes through 0555, so as root there's nothing to show.
        if std::process::Command::new("id").arg("-u").output().is_ok_and(|o| o.stdout.starts_with(b"0\n")) {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let app = exe(root.path(), "Mirage.app");
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = install(&bin.join("mirage"), &app, &HashMap::new());
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(result, Err(LinkError::NeedsAdmin));
    }

    #[test]
    fn a_translocated_app_is_refused() {
        let exe = Path::new("/private/var/folders/x/T/AppTranslocation/ABC/d/Mirage.app/Contents/MacOS/mirage-app");
        assert!(matches!(install(Path::new("/tmp/nowhere/mirage"), exe, &HashMap::new()), Err(LinkError::Refused(_))));
    }

    #[test]
    fn an_appimage_is_refused() {
        let exe = Path::new("/tmp/.mount_MirageAbC123/usr/bin/mirage-app");
        assert!(matches!(install(Path::new("/tmp/nowhere/mirage"), exe, &HashMap::new()), Err(LinkError::Refused(e)) if e.contains("AppImage")));
    }

    #[test]
    fn a_shim_names_the_executable_whatever_its_path() {
        let exe = Path::new(r"C:\Users\a%b\Mirage (beta)\mirage-app.exe");
        let text = shim(exe);
        assert!(text.contains(r#"@"C:\Users\a%%b\Mirage (beta)\mirage-app.exe" %*"#), "{text}");
        assert!(text.contains(&format!("@set {}=1", mirage_cli::COMMAND_VAR)));
    }

    #[test]
    #[cfg(windows)]
    fn the_shim_runs_the_app_as_the_command() {
        let _turn = crate::backend::one_at_a_time();
        // The shim through cmd.exe, as PowerShell or a prompt would run it, on a stand-in that echoes.
        let root = tempfile::tempdir().unwrap();
        let echo = root.path().join("echo me.cmd");
        std::fs::write(&echo, format!("@echo %{}% %*\r\n", mirage_cli::COMMAND_VAR)).unwrap();
        let link = root.path().join("mirage.cmd");
        std::fs::write(&link, shim(&echo)).unwrap();
        let out = std::process::Command::new(&link).args(["use", "research"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1 use research");
        assert_eq!(target(&link).unwrap(), echo);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_admin_scripts_quote_their_arguments() {
        let _turn = crate::backend::one_at_a_time();
        use admin::{INSTALL_SCRIPT, UNINSTALL_SCRIPT, osascript};
        // The same AppleScript an administrator runs, minus the administrator: a path with a space and quotes.
        let root = tempfile::tempdir().unwrap();
        let app = exe(root.path(), "Mirage \"Beta\" 'x'.app");
        let link = root.path().join("new bin/mirage");
        let run = |script: &str, args: &[&str]| {
            let out = osascript("", script, args).unwrap();
            assert!(out.stderr.is_empty() || !out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            out.status.success()
        };
        assert!(run(INSTALL_SCRIPT, &[&app.to_string_lossy(), &link.to_string_lossy()]));
        assert_eq!(std::fs::read_link(&link).unwrap(), app);
        let older = exe(root.path(), "Old.app");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&older, &link).unwrap();
        assert!(run(INSTALL_SCRIPT, &[&app.to_string_lossy(), &link.to_string_lossy()]), "a link to another Mirage is replaced");
        assert_eq!(std::fs::read_link(&link).unwrap(), app);
        assert!(run(UNINSTALL_SCRIPT, &[&link.to_string_lossy()]));
        assert!(std::fs::symlink_metadata(&link).is_err());
        std::fs::write(&link, "x").unwrap();
        assert!(!run(INSTALL_SCRIPT, &[&app.to_string_lossy(), &link.to_string_lossy()]), "someone else's mirage, landed while the dialog was open, stays");
        assert!(!run(UNINSTALL_SCRIPT, &[&link.to_string_lossy()]), "a file that isn't Mirage's link stays");
        assert!(link.exists());
    }
}
