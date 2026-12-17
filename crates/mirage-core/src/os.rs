//! What differs between macOS, Linux and Windows, in one place so no crate grows its own copy:
//! finding a program on `PATH`, starting a process that inherits nothing but its standard streams
//! ([`command`]), ending a child with everything it started ([`spawn_group`]), binding a chosen
//! port while a child may briefly hold it ([`listen`]), a resolved path without Windows' `\\?\`
//! prefix ([`canonical`], and [`resolve`] for one that may not exist yet), replacing a file in one
//! step ([`write_atomic`], [`write_private`], [`write_new`]), opening a URL in the browser, and
//! what the platform's credential store is called.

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

/// The service every key mirage keeps in the credential store is saved under (the account names
/// the key). The app writes there and `live::api_key` reads there, so this never changes: keys
/// saved under it must stay findable.
pub const KEY_SERVICE: &str = "mirage";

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

/// `path` made absolute with links in its existing part resolved, as Python's `Path.resolve()`
/// does for a path that may not exist yet: the longest part that exists goes through
/// [`canonical`] (so no `\\?\` on Windows) and the rest is joined on as written. Every path
/// mirage stores or shows for an environment, a snapshot folder or a home is made here, so one
/// folder always reads the same.
pub fn resolve(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = canonical(existing) {
            return rest.iter().rev().fold(real, |p, part| p.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                existing = parent;
            }
            _ => return absolute,
        }
    }
}

/// Replaces `path` with `bytes` in one step: they go to a temp file beside it, renamed over it, so
/// a reader sees the old file or the new one, never half of one, and a failed write leaves the old
/// file as it was and no temp file behind. The file gets the permissions `std::fs::write` gives a
/// new one (0o666 less the umask). The folder must exist.
///
/// The rename is `std::fs::rename`, not tempfile's `persist`: on Windows std renames with POSIX
/// semantics, which replace a file a reader holds open with delete sharing, where `persist`'s
/// `MoveFileEx` refuses.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    replace(temp_beside(path, false, bytes)?, path)
}

/// [`write_atomic`] for a secret: only its owner may read the file (0o600 on Unix), from the
/// moment it exists.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    replace(temp_beside(path, true, bytes)?, path)
}

/// Writes `bytes` at `path` only where no file is there yet, in one step, and says whether this
/// call wrote it: when processes race to make the same file, the first one's stays and the others
/// get `false` (and then read the winner's). Nothing is left behind either way. The file is
/// private (0o600 on Unix), since the first-writer-wins files are the secrets (the control token,
/// the CA key) and the snapshot's records, which were always written so.
pub fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    match temp_beside(path, true, bytes)?.persist_noclobber(path) {
        Ok(_) => Ok(true),
        // The temp file goes when the error drops.
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.error),
    }
}

/// A temp file holding `bytes`, in `path`'s folder and named after it (`.<name>.<random>.tmp`).
fn temp_beside(path: &Path, private: bool, bytes: &[u8]) -> std::io::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let prefix = format!(".{name}.");
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).suffix(".tmp");
    // tempfile makes files private by default; a shared one gets what `std::fs::write` gives.
    #[cfg(unix)]
    if !private {
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut tmp = builder.tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    Ok(tmp)
}

/// Renames `tmp` over `path`, removing the temp file when the rename fails.
///
/// The temp file is kept before the rename, not after: on Windows `keep` clears the file's
/// temporary attribute by its path, which is gone once it is renamed (and the attribute would
/// otherwise stay on the renamed file).
fn replace(tmp: tempfile::NamedTempFile, path: &Path) -> std::io::Result<()> {
    let tmp = tmp.into_temp_path().keep().map_err(|e| e.error)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Opens `url` in the default browser.
pub fn open_url(url: &str) -> std::io::Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        command("open")
    } else if cfg!(windows) {
        // `start` would read `&` in a URL as a command separator; this handler takes it whole.
        let mut c = command("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        command("xdg-open")
    };
    command.arg(url).spawn().map(drop)
}

/// A command for `program` whose process inherits only stdin, stdout and stderr. Every process
/// mirage starts is made here (clippy's `disallowed-methods` in `clippy.toml` refuses
/// `Command::new` elsewhere); `tokio::process::Command::from` takes it for an async child, and
/// `exec` on it replaces this process the same way.
///
/// Why: a child that inherits a listening socket holds its port after mirage closes its own copy,
/// so pausing or restarting the gateway fails with "port … is in use" until the child (Inspect
/// View, a `claude -p` turn, a login shell) exits. On macOS a socket only becomes close-on-exec in
/// a second call after it is made (Darwin has no `SOCK_CLOEXEC`; std and mio both make that
/// call), and a process started from another thread in between inherits it. So there the child,
/// after `fork` and before `exec`, marks every descriptor above 2 close-on-exec, whoever opened
/// it, by listing its own descriptors (`proc_pidinfo`), or trying each number below the
/// descriptor limit if there are too many to list. Marking rather than closing leaves the
/// descriptor std reports a failed `exec` through; the pipes it gives the child are already on 0
/// to 2 by then. A caller that wants to pass another descriptor on can't use this.
///
/// The cost: std then forks instead of using `posix_spawn`, which takes longer the more memory
/// this process has (about 1.5 ms per child from a small process and 6 ms from one with 500 MB,
/// against 0.7 ms either way), and until the child's `exec` it holds every descriptor this
/// process had. A rebind waits that out ([`listen`]). That is the trade: a port busy for
/// milliseconds around a start, against one held for as long as the child lives.
///
/// Linux and Windows need nothing, so they keep std's own spawn. On Linux std, mio and tokio make
/// every socket and file close-on-exec in the call that makes it (`SOCK_CLOEXEC`, `O_CLOEXEC`), so
/// there is no moment to inherit one in, and forking there would add the cost above and fail a
/// child whose program another child's fork still holds open for writing (`ETXTBSY`). On Windows
/// std, mio and tokio make sockets and files that can't be inherited
/// (`WSA_FLAG_NO_HANDLE_INHERIT`), and std makes the standard handles it passes inheritable only
/// under its own lock around `CreateProcessW`.
#[allow(clippy::disallowed_methods, reason = "this is the one place a command is made")]
pub fn command(program: impl AsRef<OsStr>) -> std::process::Command {
    let command = std::process::Command::new(program);
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = command;
        // SAFETY: `stdio_only` runs between `fork` and `exec` and only makes system calls: it
        // doesn't allocate, lock or touch anything another thread could have held at the fork.
        unsafe { std::os::unix::process::CommandExt::pre_exec(&mut command, stdio_only) };
        command
    };
    command
}

/// Starts `command` as an async child that ends together with everything it started, and hands
/// back the [`Group`] that ends them. A client mirage runs for one chat turn is started here: its
/// program is often a launcher (npm's `claude` and `codex` are Node scripts that run the real
/// program as a child, and on Windows a `.cmd` shim runs through `cmd.exe`), so killing the one
/// process mirage started would leave the real one running after its turn.
///
/// The child is also killed when its handle is dropped (tokio's `kill_on_drop`), and reaped as
/// any tokio child is: by `wait`, or by the runtime after a drop.
///
/// A group here is not the terminal's: a signal the terminal sends this process (Ctrl-C, a
/// closed window) no longer reaches the child by itself, so a caller that can be interrupted
/// drops the group when it is.
pub fn spawn_group(command: std::process::Command) -> std::io::Result<(tokio::process::Child, Group)> {
    #[cfg(unix)]
    let command = {
        let mut command = command;
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command
    };
    let child = tokio::process::Command::from(command).kill_on_drop(true).spawn()?;
    let group = Group::of(&child);
    Ok((child, group))
}

/// A child and every process it started ([`spawn_group`]), all killed when this drops: when the
/// child has exited as much as when it hasn't, since what it started may run on.
///
/// On Unix it is the child's process group (the child leads one of its own), killed with
/// `SIGKILL`. A process that leaves the group (one that starts a session of its own, as a daemon
/// does) isn't reached. The group's id is the child's pid, which the system keeps for as long as
/// any process is in the group, so a drop after the child is reaped signals the processes it
/// left or no one.
///
/// On Windows it is a job the child is put in, which kills its processes when its last handle
/// closes (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`). Windows can only add a process to a job once it
/// runs, so one the child starts in the moment before that is outside the job; a job that can't
/// be made is logged, and the child alone is killed, as tokio does it.
#[derive(Debug)]
pub struct Group {
    #[cfg(unix)]
    id: Option<libc::pid_t>,
    #[cfg(windows)]
    _job: Option<std::os::windows::io::OwnedHandle>,
}

impl Group {
    #[cfg(unix)]
    fn of(child: &tokio::process::Child) -> Group {
        // A pid that doesn't fit is no group's: 0 would name this process's own.
        Group { id: child.id().and_then(|id| libc::pid_t::try_from(id).ok()).filter(|id| *id > 1) }
    }

    #[cfg(windows)]
    fn of(child: &tokio::process::Child) -> Group {
        let job = child.raw_handle().map(job_of).transpose().unwrap_or_else(|e| {
            tracing::warn!("can't put a child process in a job, so only it is killed when it is stopped, not what it starts: {e}");
            None
        });
        Group { _job: job }
    }

    #[cfg(not(any(unix, windows)))]
    fn of(_: &tokio::process::Child) -> Group {
        Group {}
    }
}

#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            // SAFETY: a plain system call, on a group id that is this child's alone (above). It
            // fails harmlessly when the group is empty.
            unsafe { libc::killpg(id, libc::SIGKILL) };
        }
    }
}

/// A new job that kills its processes when its handle closes, with `process` in it.
#[cfg(windows)]
fn job_of(process: std::os::windows::io::RawHandle) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    // SAFETY: no security attributes and no name: a new job of this process's own.
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a handle the call above just made, which nothing else owns or closes.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    // SAFETY: the limits are plain integers, so zeroes are a valid value (no limit set).
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
    // SAFETY: `limits` is the struct this information class takes, and `size` its size.
    if unsafe { SetInformationJobObject(job.as_raw_handle(), JobObjectExtendedLimitInformation, std::ptr::from_ref(&limits).cast(), size) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both handles are open: the job's is owned here, the process's by its `Child`.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(job)
}

/// How long [`listen`] waits for a busy port to come free.
pub const LISTEN_PATIENCE: std::time::Duration = std::time::Duration::from_millis(500);

/// A TCP listener on `addr`, made on the current tokio runtime. A port that is busy is tried again
/// for up to [`LISTEN_PATIENCE`] before it fails: between `fork` and `exec` a child holds every
/// descriptor this process had, the gateway's listening socket included ([`command`]; std's own
/// spawn has a shorter such moment too), so for a few milliseconds a port mirage has just closed
/// can still read as in use. A port something else listens on fails, only later. Every listener
/// on a port someone chose is made here; one on port 0 needs no waiting.
pub async fn listen(addr: &str) -> std::io::Result<tokio::net::TcpListener> {
    let start = std::time::Instant::now();
    loop {
        match tokio::net::TcpListener::bind(addr).await {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && start.elapsed() < LISTEN_PATIENCE => {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            done => return done,
        }
    }
}

/// Marks every descriptor above stderr close-on-exec. Called in the child before `exec`, so it
/// allocates nothing and makes only system calls.
#[cfg(target_os = "macos")]
fn stdio_only() -> std::io::Result<()> {
    const ROOM: usize = 1024;
    // SAFETY: `proc_fdinfo` is plain integers, so zeroes are a valid value.
    let mut open: [libc::proc_fdinfo; ROOM] = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&open) as libc::c_int;
    // SAFETY: the buffer is `size` bytes; the call fills it with this process's descriptors and
    // returns how many bytes it wrote.
    let filled = unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDLISTFDS, 0, open.as_mut_ptr().cast(), size) };
    if filled > 0 && filled < size {
        for info in &open[..filled as usize / std::mem::size_of::<libc::proc_fdinfo>()] {
            if info.proc_fd > 2 {
                // SAFETY: setting a flag on a descriptor; at worst it's already closed.
                unsafe { libc::fcntl(info.proc_fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            }
        }
        return Ok(());
    }
    // A full buffer may have left some out (or the list failed): try every number below the
    // limit on open descriptors, the process's capped by the kernel's, as `getdtablesize` gives it.
    // SAFETY: a plain system call.
    for fd in 3..unsafe { libc::getdtablesize() } {
        // SAFETY: as above; most numbers aren't open, and the call fails harmlessly on them.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok(())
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
        assert_eq!(which("tool", Some(&path)), Some(second));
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

    /// A listening socket that is inheritable when a process starts, as one is on macOS between
    /// the call that makes it and the one that marks it close-on-exec, stays this process's alone:
    /// once it closes, its port is free again while the process runs on.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_process_started_while_a_socket_is_inheritable_leaves_its_port() {
        use std::os::fd::AsRawFd;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // SAFETY: clearing the descriptor's flags; it stays open and ours.
        assert_eq!(unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_SETFD, 0) }, 0);
        let mut child = command("sleep").arg("30").stdin(std::process::Stdio::null()).spawn().unwrap();
        drop(listener);
        // Another test's process holds every descriptor for the moment between its fork and its
        // exec, so a port can be busy for a few milliseconds; the child here would hold it 30 s.
        let start = std::time::Instant::now();
        let again = loop {
            match std::net::TcpListener::bind(("127.0.0.1", port)) {
                Err(e) if start.elapsed() < std::time::Duration::from_secs(2) => drop(e),
                done => break done,
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(again.is_ok(), "the child kept port {port}: {:?}", again.err());
    }

    /// A child that started a process of its own, which would write a file a second later, as a
    /// launcher starts the program it is for: ending the group ends both.
    #[tokio::test]
    #[cfg(unix)]
    async fn ending_a_group_ends_what_its_child_started() {
        use tokio::io::AsyncBufReadExt;
        let dir = tempfile::tempdir().unwrap();
        let late = dir.path().join("late");
        let mut launcher = command("sh");
        launcher.arg("-c").arg(r#"(sleep 1; : > "$0") & echo started; wait"#).arg(&late).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped());
        let (mut child, group) = spawn_group(launcher).unwrap();
        let mut line = String::new();
        tokio::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).await.unwrap();
        assert_eq!(line, "started\n");
        drop(group);
        assert!(!child.wait().await.unwrap().success(), "the child is killed, and reaped all the same");
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(!late.exists(), "what the child started ran on");
    }

    /// A child that exits by itself keeps its exit code, and what it left running ends with the group.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_group_whose_child_has_exited_ends_what_it_left() {
        let dir = tempfile::tempdir().unwrap();
        let late = dir.path().join("late");
        let null = std::process::Stdio::null;
        let mut launcher = command("sh");
        launcher.arg("-c").arg(r#"(sleep 1; : > "$0") & exit 3"#).arg(&late).stdin(null()).stdout(null()).stderr(null());
        let (mut child, group) = spawn_group(launcher).unwrap();
        assert_eq!(child.wait().await.unwrap().code(), Some(3));
        drop(group);
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(!late.exists(), "what the child left ran on");
    }

    /// The child is the group's leader, so the group's signal reaches no process of this one's:
    /// the test's own process and its other children are in another group.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_group_is_the_childs_own() {
        let mut sleeper = command("sleep");
        sleeper.arg("30").stdin(std::process::Stdio::null());
        let (child, group) = spawn_group(sleeper).unwrap();
        let pid = libc::pid_t::try_from(child.id().unwrap()).unwrap();
        // SAFETY: plain system calls that read a process's group.
        let (theirs, ours) = unsafe { (libc::getpgid(pid), libc::getpgrp()) };
        assert_eq!(theirs, pid);
        assert_ne!(theirs, ours);
        drop(group);
    }

    /// A `.cmd` shim runs in `cmd.exe`, which here starts another `cmd.exe` that would write a
    /// file a few seconds later: closing the job ends that one too.
    #[tokio::test]
    #[cfg(windows)]
    async fn ending_a_group_ends_what_its_child_started() {
        let dir = tempfile::tempdir().unwrap();
        // `%~dp0` is the script's own folder.
        std::fs::write(dir.path().join("inner.cmd"), "@echo off\r\nping -n 4 127.0.0.1 > nul\r\necho late > \"%~dp0late.txt\"\r\n").unwrap();
        std::fs::write(dir.path().join("outer.cmd"), "@echo off\r\necho started > \"%~dp0started.txt\"\r\ncmd /c \"%~dp0inner.cmd\"\r\n").unwrap();
        let mut launcher = command(dir.path().join("outer.cmd"));
        launcher.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        let (child, group) = spawn_group(launcher).unwrap();
        let start = std::time::Instant::now();
        while !dir.path().join("started.txt").exists() {
            assert!(start.elapsed() < std::time::Duration::from_secs(20), "the shim never started");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        drop(group);
        drop(child);
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
        assert!(!dir.path().join("late.txt").exists(), "what the shim started ran on");
    }

    #[test]
    fn resolve_follows_links_in_the_part_that_exists() {
        let dir = tempfile::tempdir().unwrap();
        let real = canonical(dir.path()).unwrap();
        std::fs::create_dir(real.join("real")).unwrap();
        assert_eq!(resolve(&dir.path().join("real")), real.join("real"));
        assert_eq!(resolve(&dir.path().join("real/missing/file")), real.join("real/missing/file"), "the rest joined on as written");
        assert_eq!(resolve(&dir.path().join("real/../missing")), real.join("missing"), "`..` in the existing part goes");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(real.join("real"), real.join("link")).unwrap();
            assert_eq!(resolve(&dir.path().join("link/missing")), real.join("real/missing"));
        }
        let relative = resolve(Path::new("no-such-folder-here/x"));
        assert!(relative.is_absolute() && relative.ends_with("no-such-folder-here/x"), "{relative:?}");
    }

    #[test]
    #[cfg(windows)]
    fn resolved_paths_have_no_verbatim_prefix() {
        let dir = tempfile::tempdir().unwrap();
        for p in [dir.path().to_path_buf(), dir.path().join("missing"), canonical(dir.path()).unwrap()] {
            let resolved = resolve(&p).display().to_string();
            assert!(!resolved.starts_with(r"\\?\"), "{resolved}");
        }
        // One spelled with the prefix (a path an older build saved) reads the same without it.
        let verbatim = dir.path().canonicalize().unwrap();
        assert_eq!(resolve(&verbatim), resolve(dir.path()));
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn an_atomic_write_replaces_the_file_and_leaves_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        write_atomic(&file, b"one").unwrap();
        write_atomic(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        write_private(&file, b"three").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"three");
        assert_eq!(names(dir.path()), ["settings.json"]);
    }

    #[test]
    fn a_failed_atomic_write_leaves_what_was_there_and_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        // A folder where the file would go: the rename over it fails.
        let target = dir.path().join("taken");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("inside"), "kept").unwrap();
        assert!(write_atomic(&target, b"new").is_err());
        assert!(write_private(&target, b"new").is_err());
        assert_eq!(std::fs::read_to_string(target.join("inside")).unwrap(), "kept");
        assert_eq!(names(dir.path()), ["taken"]);
        assert!(write_atomic(&dir.path().join("no-folder").join("file"), b"new").is_err(), "the folder must exist");
    }

    #[test]
    fn the_first_new_write_wins() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("token");
        assert!(write_new(&file, b"first").unwrap());
        assert!(!write_new(&file, b"second").unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        assert_eq!(names(dir.path()), ["token"]);
    }

    #[test]
    #[cfg(unix)]
    fn private_files_are_the_owners_and_shared_ones_as_std_writes_them() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |name: &str| std::fs::metadata(dir.path().join(name)).unwrap().permissions().mode() & 0o777;
        std::fs::write(dir.path().join("std"), "").unwrap();
        write_atomic(&dir.path().join("shared"), b"").unwrap();
        write_private(&dir.path().join("private"), b"").unwrap();
        write_new(&dir.path().join("new"), b"").unwrap();
        assert_eq!(mode("shared"), mode("std"));
        assert_eq!((mode("private"), mode("new")), (0o600, 0o600));
    }

    #[test]
    fn a_program_that_isnt_there_fails_to_start() {
        let err = command("mirage-no-such-program").spawn().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert!(command(std::env::current_exe().unwrap()).arg("--list").output().unwrap().status.success(), "and one that is runs");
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
