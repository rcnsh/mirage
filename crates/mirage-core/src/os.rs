//! What differs between macOS, Linux and Windows, in one place so no crate grows its own copy:
//! finding a program on `PATH`, opening a URL in the browser, and what the platform's credential
//! store is called.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// What the platform's credential store is called, as messages name it. The app keeps its keys
/// there through Rune's credentials API; `live::api_key` reads the same items.
pub const KEY_STORE: &str = if cfg!(target_os = "macos") {
    "the Keychain"
} else if cfg!(windows) {
    "Credential Manager"
} else {
    "the keyring"
};

/// The `PATH` in `env`, a copy of an environment (`std::env::vars()`, a shell's). Windows names
/// the variable `Path` and matches names in any case, but a map doesn't, so there any spelling counts.
pub fn path_in(env: &std::collections::HashMap<String, String>) -> Option<&OsStr> {
    let value = env.get("PATH").or_else(|| if cfg!(windows) { env.iter().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|(_, v)| v) } else { None });
    value.map(OsStr::new)
}

/// Where `program` is: a path to a runnable file, or a name found on `path` (a `PATH` value).
/// On Windows a name without an extension also matches `program.exe`, `.cmd` and the rest of
/// `PATHEXT`, as a shell finds it; elsewhere a file must have an execute bit.
pub fn which(program: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    if program.contains('/') || (cfg!(windows) && program.contains('\\')) {
        let p = PathBuf::from(program);
        return candidates(&p).find(|c| runnable(c));
    }
    std::env::split_paths(path?).flat_map(|dir| candidates(&dir.join(program)).collect::<Vec<_>>()).find(|c| runnable(c))
}

/// The files `p` can mean: itself, and on Windows with no extension, itself with each of `PATHEXT`'s.
fn candidates(p: &Path) -> impl Iterator<Item = PathBuf> {
    let mut out = vec![p.to_path_buf()];
    if cfg!(windows) && p.extension().is_none() {
        let exts = std::env::var("PATHEXT").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
        out.splice(0..0, exts.split(';').filter(|e| !e.is_empty()).map(|e| p.with_extension(e.trim_start_matches('.').to_ascii_lowercase())));
    }
    out.into_iter()
}

fn runnable(p: &Path) -> bool {
    let Ok(meta) = p.metadata() else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// `path` with links resolved, as a person would write it: on Windows without the `\\?\` prefix
/// `canonicalize` adds, which shells and messages show as noise and some programs refuse.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let p = path.canonicalize()?;
    if cfg!(windows)
        && let Some(rest) = p.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return Ok(PathBuf::from(rest));
    }
    Ok(p)
}

/// Opens `url` in the default browser.
pub fn open_url(url: &str) -> std::io::Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        // `start` would read `&` in a URL as a command separator; this handler takes it whole.
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        std::process::Command::new("xdg-open")
    };
    command.arg(url).spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }

    #[test]
    fn finds_a_program_on_the_path_in_order() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = std::env::join_paths([a.path(), b.path()]).unwrap();
        let file = if cfg!(windows) { "tool.exe" } else { "tool" };
        assert_eq!(which("tool", Some(&path)), None);
        let second = program(b.path(), file);
        assert_eq!(which("tool", Some(&path)), Some(second.clone()));
        let first = program(a.path(), file);
        assert_eq!(which("tool", Some(&path)), Some(first.clone()));
        assert_eq!(which(&first.display().to_string(), None), Some(first), "a path is taken as it is");
        assert_eq!(which("tool", None), None);
    }

    #[test]
    #[cfg(unix)]
    fn a_file_without_an_execute_bit_isnt_a_program() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = program(dir.path(), "tool");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(which("tool", Some(dir.path().as_os_str())), None);
    }

    #[test]
    fn path_is_read_in_the_case_the_platform_matches() {
        let env = std::collections::HashMap::from([("Path".to_owned(), "C:\\bin".to_owned())]);
        assert_eq!(path_in(&env).is_some(), cfg!(windows), "Windows' own spelling");
        let env = std::collections::HashMap::from([("PATH".to_owned(), "/bin".to_owned())]);
        assert_eq!(path_in(&env), Some(OsStr::new("/bin")));
    }

    #[test]
    #[cfg(windows)]
    fn a_cmd_shim_is_found_by_its_bare_name() {
        let dir = tempfile::tempdir().unwrap();
        let shim = program(dir.path(), "claude.cmd");
        assert_eq!(which("claude", Some(dir.path().as_os_str())), Some(shim));
    }
}
