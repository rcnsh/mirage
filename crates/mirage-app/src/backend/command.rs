//! The `mirage` command as the commands the app gives you to copy spell it, and the link that
//! puts this app on the PATH as `mirage`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mirage_core::os::resolve;
use mirage_gateway::clientenv::Shell;

use super::outside::Executable;
use super::{Backend, read, write};
use crate::cli_link::{self, CliStatus, LinkError};
use crate::settings::DEFAULT_PORT;
use crate::shellenv;

impl Backend {
    /// What `mirage gateway` needs to find this gateway, when it isn't the default:
    /// `MIRAGE_URL=… MIRAGE_HOME=… ` (with a trailing space; in PowerShell `$env:MIRAGE_URL = …; `),
    /// else nothing.
    pub fn env_prefix(&self) -> String {
        let mut parts = Vec::new();
        let port = self.gateway_info().port;
        if port != DEFAULT_PORT {
            parts.push(Shell::native().prefix("MIRAGE_URL", &format!("http://127.0.0.1:{port}")));
        }
        let default_home = std::env::home_dir().map(|h| resolve(&h.join(".mirage")));
        if default_home.as_deref() != Some(self.home()) {
            parts.push(Shell::native().prefix("MIRAGE_HOME", &self.home().display().to_string()));
        }
        parts.concat()
    }

    /// `mirage` as a terminal should run it to reach this gateway: the env prefix, then `mirage`
    /// when the login shell has it on its PATH, else this executable's path (the app's executable
    /// is the command too), so a copied command works on a fresh install.
    pub fn mirage_command(&self) -> String {
        format!("{}{}", self.env_prefix(), read(&self.0.program))
    }

    pub(super) fn refresh_program(&self) {
        write(&self.0.program, mirage_program(&self.env(), resolved(&self.0.executable).ok().as_deref()));
    }

    /// This app's executable as it is now, links resolved: what the `mirage` link points at.
    /// When it can't be found (the app was moved while it runs), the commands the app gives to
    /// copy stop naming where it was.
    fn executable(&self) -> Result<PathBuf, String> {
        let found = resolved(&self.0.executable);
        if found.is_err() {
            self.refresh_program();
        }
        found
    }

    /// Whether `mirage` is installed at `cli_link::link()`, and what a terminal runs.
    pub fn cli_status(&self) -> Result<CliStatus, String> {
        // What a terminal runs depends on the login shell's PATH, which arrives during startup
        // (within its 10 s limit); before it, the process PATH of an app opened from Finder.
        self.wait_started(Duration::from_secs(12));
        let exe = self.executable()?;
        if let Some(why) = cli_link::unlinkable(&exe) {
            return Err(why);
        }
        Ok(cli_link::status(&cli_link::link(), &exe, &self.env()))
    }

    /// Links `cli_link::link()` to this app, asking for an administrator (macOS) when this user can't.
    pub fn install_cli(&self) -> Result<(), String> {
        let (link, exe) = (cli_link::link(), self.executable()?);
        let done = match cli_link::install(&link, &exe, &self.env()) {
            Ok(()) => Ok(()),
            Err(LinkError::NeedsAdmin) => cli_link::install_as_admin(&link, &exe),
            Err(LinkError::Refused(e) | LinkError::Failed(e)) => Err(e),
        };
        self.refresh_program();
        done
    }

    /// Removes the link, if it's a link to a Mirage.
    pub fn uninstall_cli(&self) -> Result<(), String> {
        let link = cli_link::link();
        let done = match cli_link::uninstall(&link, &self.executable()?, &self.env()) {
            Ok(()) => Ok(()),
            Err(LinkError::NeedsAdmin) => cli_link::uninstall_as_admin(&link),
            Err(LinkError::Refused(e) | LinkError::Failed(e)) => Err(e),
        };
        self.refresh_program();
        done
    }

    /// The command that starts Claude Code on this gateway as a new session.
    pub fn env_command(&self) -> String {
        format!("{} claude", self.mirage_command())
    }

    /// The command that starts Codex on this gateway as a new session.
    pub fn codex_command(&self) -> String {
        format!("{} codex", self.mirage_command())
    }
}

/// Where `executable` is now, links resolved, or why it can't be found.
pub(super) fn resolved(executable: &Executable) -> Result<PathBuf, String> {
    executable().and_then(|e| mirage_core::os::canonical(&e)).map_err(|e| format!("can't find Mirage's executable: {e}"))
}

/// `mirage` if the first one on `env`'s PATH is this app (`exe`, through the link Settings
/// installs), else `exe` as the terminal's shell runs a path: another `mirage` there (an old `cargo install`, some other
/// tool of that name) may not have the subcommands the recipes use. `mirage` when there's no `exe`.
pub(super) fn mirage_program(env: &HashMap<String, String>, exe: Option<&Path>) -> String {
    let Some(exe) = exe else { return "mirage".into() };
    let ours = shellenv::which("mirage", env).is_some_and(|p| cli_link::runs(&p, exe));
    if ours { "mirage".into() } else { Shell::native().program(&exe.display().to_string()) }
}

// Its one test needs a POSIX shell script, so the module is Unix's: elsewhere its imports would go unused.
#[cfg(all(test, unix))]
mod tests {
    use mirage_gateway::clientenv;

    use super::*;

    #[test]
    fn the_command_is_mirage_when_the_path_runs_this_app_else_its_executable() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("Mirage Beta.app/Contents/MacOS/mirage-app");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let full = clientenv::sh_quote(&exe.display().to_string());
        assert!(full.starts_with('\''), "quoted, since the path has a space: {full}");
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let env = HashMap::from([("PATH".to_owned(), bin.display().to_string())]);
        assert_eq!(mirage_program(&env, Some(&exe)), full, "nothing on the PATH");
        let mirage = bin.join("mirage");
        std::fs::write(&mirage, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&mirage, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(mirage_program(&env, Some(&exe)), full, "someone else's mirage");
        std::fs::remove_file(&mirage).unwrap();
        std::os::unix::fs::symlink(&exe, &mirage).unwrap();
        assert_eq!(mirage_program(&env, Some(&exe)), "mirage", "the link Settings installs");
        assert_eq!(mirage_program(&HashMap::new(), None), "mirage");
    }
}
