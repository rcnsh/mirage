//! What differs between macOS, Linux and Windows: processes, ports, paths and atomic file writes.
//! Every crate uses these rather than a copy of its own.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Windows spells the variable `Path` and matches names in any case, but a map doesn't.
pub fn path_in(env: &std::collections::HashMap<String, String>) -> Option<&OsStr> {
    let value = env.get("PATH").or_else(|| if cfg!(windows) { env.iter().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|(_, v)| v) } else { None });
    value.map(OsStr::new)
}

/// On Windows a name without an extension also matches each `PATHEXT` extension, as a shell finds
/// it (`claude` finds `claude.cmd`).
pub fn which(program: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    if program.contains('/') || (cfg!(windows) && program.contains('\\')) {
        let p = PathBuf::from(program);
        return candidates(&p).find(|c| runnable(c));
    }
    std::env::split_paths(path?).flat_map(|dir| candidates(&dir.join(program)).collect::<Vec<_>>()).find(|c| runnable(c))
}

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

/// `canonicalize` without the `\\?\` prefix it adds on Windows, which some programs refuse.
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

/// Python's `Path.resolve()` for a path that may not exist yet: the longest existing part goes
/// through [`canonical`], the rest is joined on as written. Every path mirage stores or shows for
/// an environment, a snapshot or a home is made here, so one folder always reads the same.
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

/// Readers see the old file or the new one, never half; a failed write leaves the old file and no
/// temp file. Permissions are what `std::fs::write` gives. The folder must exist.
///
/// The rename is `std::fs::rename`, not tempfile's `persist`: on Windows std renames with POSIX
/// semantics, which replace a file a reader holds open with delete sharing, where `persist`'s
/// `MoveFileEx` refuses.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    replace(temp_beside(path, false, bytes)?, path)
}

/// [`write_atomic`] for a secret: owner-only from the moment it holds anything (0o600 on Unix; on Windows its
/// owner's alone, with nothing inherited from its folder).
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    replace(temp_beside(path, true, bytes)?, path)
}

/// Writes only where no file is there yet; `false` means another writer won. The file is private,
/// since the first-writer-wins files are the secrets (control token, CA key) and snapshot records.
pub fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    match temp_beside(path, true, bytes)?.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.error),
    }
}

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
    let mut tmp = builder.tempfile_in(dir)?;
    // Where the folder's file system keeps no permissions (FAT), the file stays as private as its folder.
    #[cfg(windows)]
    if private && let Err(e) = owners_alone(tmp.path()) {
        tracing::warn!("{} is in a folder whose permissions it keeps, since its own couldn't be set: {e}", path.display());
    }
    #[cfg(not(any(unix, windows)))]
    let _ = private;
    tmp.write_all(bytes)?;
    Ok(tmp)
}

/// The owner's rights in full and no one else's, with nothing inherited (a protected DACL), in SDDL.
#[cfg(windows)]
const OWNERS_ALONE: &str = "(A;;FA;;;OW)";

/// Gives the file at `path` to its owner alone. `true` when it had been anyone else's as well.
#[cfg(windows)]
pub fn owners_alone(path: &Path) -> std::io::Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SE_FILE_OBJECT, SetNamedSecurityInfoW};
    use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION};
    if dacl_of(path)?.strip_prefix("D:P").is_some_and(|rest| rest.trim_start_matches(|c: char| c != '(') == OWNERS_ALONE) {
        return Ok(false);
    }
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let sddl: Vec<u16> = format!("D:P{OWNERS_ALONE}").encode_utf16().chain([0]).collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: `sddl` is a NUL-ended string that outlives the call, and `descriptor` receives memory this
    // function frees below.
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut descriptor, std::ptr::null_mut()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let (mut present, mut defaulted, mut dacl): (i32, i32, *mut ACL) = (0, 0, std::ptr::null_mut());
    // SAFETY: `descriptor` is the one the call above made; `dacl` points into it and is used before it is freed.
    let set = unsafe {
        match GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) {
            0 => Err(std::io::Error::last_os_error()),
            _ => match SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            ) {
                0 => Ok(true),
                code => Err(std::io::Error::from_raw_os_error(code as i32)),
            },
        }
    };
    // SAFETY: memory the conversion above allocated, freed once.
    unsafe { LocalFree(descriptor) };
    set
}

/// Who may do what with the file at `path`, as SDDL (`D:P(A;;FA;;;OW)`).
#[cfg(windows)]
pub fn dacl_of(path: &Path) -> std::io::Result<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: `name` is a NUL-ended path that outlives the call; only the descriptor is asked for, which this
    // function frees below.
    let code = unsafe {
        GetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut descriptor)
    };
    if code != 0 {
        return Err(std::io::Error::from_raw_os_error(code as i32));
    }
    let (mut text, mut len) = (std::ptr::null_mut::<u16>(), 0u32);
    // SAFETY: `descriptor` is the one the call above made; `text` receives a string of `len` units, NUL included,
    // that is copied before both are freed.
    unsafe {
        let read = match ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor, 1, DACL_SECURITY_INFORMATION, &mut text, &mut len) {
            0 => Err(std::io::Error::last_os_error()),
            _ => Ok(String::from_utf16_lossy(std::slice::from_raw_parts(text, len as usize)).trim_end_matches('\0').to_owned()),
        };
        LocalFree(text.cast());
        LocalFree(descriptor);
        read
    }
}

/// `keep` comes before the rename: on Windows it clears the temporary attribute by path, which is
/// gone once renamed (and the attribute would stay on the renamed file).
fn replace(tmp: tempfile::NamedTempFile, path: &Path) -> std::io::Result<()> {
    let tmp = tmp.into_temp_path().keep().map_err(|e| e.error)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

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

/// A command whose process inherits only stdin, stdout and stderr.
///
/// On macOS (no `SOCK_CLOEXEC`) the child marks every descriptor above 2 close-on-exec between
/// `fork` and `exec`. Marking rather than closing keeps the descriptor std reports a failed `exec`
/// through. A caller that wants to pass another descriptor on can't use this. The cost: std forks
/// instead of `posix_spawn` (about 1.5 ms per child from a small process, 6 ms from one with
/// 500 MB, against 0.7 ms), and the child holds every descriptor until `exec` ([`listen`] waits
/// that out).
///
/// Linux keeps std's spawn: its sockets and files are already close-on-exec, and forking would
/// fail a child whose program another child's fork still holds open for writing (`ETXTBSY`).
/// Windows keeps it too: std, mio and tokio create sockets and files non-inheritable
/// (`WSA_FLAG_NO_HANDLE_INHERIT`), and std makes the handles it passes inheritable only under its own lock
/// around `CreateProcessW`.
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

/// Starts `command` so that dropping the [`Group`] ends it and everything it started, as does this process
/// ending without dropping it (killed outright, crashed).
///
/// The group is not the terminal's, so Ctrl-C no longer reaches the child: a caller that can be
/// interrupted must drop the group when it is.
pub fn spawn_group(command: std::process::Command) -> std::io::Result<(tokio::process::Child, Group)> {
    #[cfg(unix)]
    let command = {
        let mut command = command;
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command
    };
    // Started suspended, so it is in its job before it runs and can start nothing outside it.
    #[cfg(windows)]
    let command = {
        let mut command = command;
        std::os::windows::process::CommandExt::creation_flags(&mut command, windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
        command
    };
    let child = tokio::process::Command::from(command).kill_on_drop(true).spawn()?;
    let group = Group::of(&child);
    #[cfg(windows)]
    resume(&child)?;
    Ok((child, group))
}

/// Killed on drop even after the child has exited, since what it started may run on.
///
/// On Unix the group's id is the child's pid, which the system keeps while any process is in the
/// group, so a drop after the child is reaped can't signal a stranger.
#[derive(Debug)]
pub struct Group {
    #[cfg(unix)]
    id: Option<libc::pid_t>,
    /// Ends the group when this process ends without dropping it, which nothing here can run for.
    #[cfg(unix)]
    _watcher: Option<tokio::process::Child>,
    #[cfg(windows)]
    _job: Option<std::os::windows::io::OwnedHandle>,
}

impl Group {
    #[cfg(unix)]
    fn of(child: &tokio::process::Child) -> Group {
        // A pid that doesn't fit is no group's: 0 would name this process's own.
        let id = child.id().and_then(|id| libc::pid_t::try_from(id).ok()).filter(|id| *id > 1);
        let watcher = id.and_then(|id| watcher(id).inspect_err(|e| tracing::warn!("can't start the watcher of a child process, so it runs on if this process is killed outright: {e}")).ok());
        Group { id, _watcher: watcher }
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

/// A shell in the group `id` that kills the group, itself included, when its input ends. Its input is a pipe
/// only this process holds the other end of, so it ends when this process does, however that happens. Being in
/// the group keeps the group's id from going to another process while the shell waits, so it never kills a
/// stranger; dropping the [`Group`] kills it with the rest. It ignores the signals a client that handles them
/// could send its own group, which would otherwise end the shell and leave the client unwatched; one sent in the
/// moment before the shell has said so still does.
#[cfg(unix)]
fn watcher(id: libc::pid_t) -> std::io::Result<tokio::process::Child> {
    use std::process::Stdio;
    let mut shell = command("/bin/sh");
    shell.arg("-c").arg("trap '' HUP INT QUIT TERM PIPE ALRM USR1 USR2 TSTP TTIN TTOU; read _; kill -KILL 0").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut shell, id);
    tokio::process::Command::from(shell).kill_on_drop(true).spawn()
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

/// Lets a child started suspended run. The standard library keeps the main thread's handle to itself, so the
/// thread is found among the system's by its process; a process that hasn't run yet has only that one.
#[cfg(windows)]
fn resume(child: &tokio::process::Child) -> std::io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
    let Some(process) = child.id() else { return Ok(()) };
    // SAFETY: a snapshot of every thread on the system; the process id is ignored for this kind.
    let threads = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if threads == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a handle the call above just made, which nothing else owns or closes.
    let threads = unsafe { OwnedHandle::from_raw_handle(threads) };
    // SAFETY: plain integers, so zeroes are a valid value; the size is set as the calls below require.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut resumed = false;
    // SAFETY: the snapshot is open and `entry` is the struct both calls fill, with its size set.
    let mut more = unsafe { Thread32First(threads.as_raw_handle(), &raw mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process {
            // SAFETY: opens a thread by the id the snapshot gave; a null handle is checked for.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if !thread.is_null() {
                // SAFETY: a handle the call above just made, which nothing else owns or closes.
                let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
                // SAFETY: the handle is open and was opened with the right to resume.
                resumed |= unsafe { ResumeThread(thread.as_raw_handle()) } != u32::MAX;
            }
        }
        // SAFETY: as for `Thread32First`.
        more = unsafe { Thread32Next(threads.as_raw_handle(), &raw mut entry) } != 0;
    }
    if resumed { Ok(()) } else { Err(std::io::Error::other("the child was started suspended and its thread couldn't be resumed")) }
}

pub const LISTEN_PATIENCE: std::time::Duration = std::time::Duration::from_millis(500);

/// Retries a busy port for [`LISTEN_PATIENCE`]: a forked child holds this process's sockets until
/// it execs ([`command`]). Every listener on a chosen port is made here.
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

/// Runs in the child between `fork` and `exec`: it must allocate nothing and make only system calls.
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

    #[tokio::test]
    #[cfg(windows)]
    async fn a_grouped_child_started_suspended_runs() {
        let mut starting = command("cmd");
        starting.args(["/c", "exit", "7"]);
        let (mut child, _group) = spawn_group(starting).unwrap();
        assert_eq!(child.wait().await.unwrap().code(), Some(7));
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

    /// What [`a_group_ends_when_the_process_that_started_it_is_killed`] starts and kills: this test binary run for
    /// this one test, which holds a group and never drops it. On its own it does nothing.
    #[tokio::test]
    #[cfg(unix)]
    async fn stands_in_for_a_process_that_holds_a_group() {
        let Some(told) = std::env::var_os("MIRAGE_TEST_GROUP_HOLDER") else { return };
        let mut launcher = command("sh");
        launcher.arg("-c").arg("trap '' TERM; sleep 600 & sleep 600").stdin(std::process::Stdio::null());
        let (child, _group) = spawn_group(launcher).unwrap();
        std::fs::write(told, child.id().unwrap().to_string()).unwrap();
        std::future::pending::<()>().await;
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn a_group_ends_when_the_process_that_started_it_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let told = dir.path().join("group");
        let mut holder = command(std::env::current_exe().unwrap());
        holder.args(["--exact", "os::tests::stands_in_for_a_process_that_holds_a_group", "--nocapture"]).env("MIRAGE_TEST_GROUP_HOLDER", &told);
        let mut holder = holder.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let start = std::time::Instant::now();
        let group: libc::pid_t = loop {
            if let Some(id) = std::fs::read_to_string(&told).ok().and_then(|id| id.parse().ok()) {
                break id;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(30), "the holder never started its group");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        // SAFETY: plain system calls on the group this test's holder started: signal 0 only asks whether it has
        // a process.
        let signal = |signal| unsafe { libc::killpg(group, signal) } == 0;
        // A client that handles a signal may send it to its own group, which must not end the watch on it. Both
        // shells are given a moment to have set what they ignore.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(signal(libc::SIGTERM));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(signal(0), "the client ignores the signal");
        holder.kill().unwrap();
        holder.wait().unwrap();
        let killed = std::time::Instant::now();
        while signal(0) && killed.elapsed() < std::time::Duration::from_secs(10) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        // Killed only while it is there: once the group is gone its id may be another's.
        let ran_on = signal(0) && signal(libc::SIGKILL);
        assert!(!ran_on, "the group ran on after the process that started it was killed");
    }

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

    #[tokio::test]
    #[cfg(windows)]
    async fn ending_a_group_ends_what_its_child_started() {
        let dir = tempfile::tempdir().unwrap();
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
        // A folder where the file would go makes the rename fail.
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
    #[cfg(windows)]
    fn private_files_are_the_owners_and_shared_ones_as_std_writes_them() {
        let dir = tempfile::tempdir().unwrap();
        let dacl = |name: &str| dacl_of(&dir.path().join(name)).unwrap();
        std::fs::write(dir.path().join("std"), "").unwrap();
        write_atomic(&dir.path().join("shared"), b"").unwrap();
        write_private(&dir.path().join("private"), b"secret").unwrap();
        write_new(&dir.path().join("new"), b"secret").unwrap();
        assert_eq!(dacl("shared"), dacl("std"));
        assert!(!dacl("std").starts_with("D:P"), "a file takes its folder's permissions: {}", dacl("std"));
        for private in ["private", "new"] {
            let dacl = dacl(private);
            assert!(dacl.starts_with("D:P") && dacl.ends_with(OWNERS_ALONE) && dacl.matches('(').count() == 1, "{private}: {dacl}");
            assert_eq!(std::fs::read(dir.path().join(private)).unwrap(), b"secret", "its owner still reads it");
        }
        // Windows' own account of it: one entry, the owner's, not inherited.
        let listed = command("icacls").arg(dir.path().join("private")).output().unwrap();
        let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
        assert!(listed.contains("OWNER RIGHTS:(F)") && !listed.contains("(I)"), "{listed}");
        write_private(&dir.path().join("private"), b"again").unwrap();
        assert_eq!(std::fs::read(dir.path().join("private")).unwrap(), b"again", "and replaces it");

        let loose = dir.path().join("std");
        assert!(owners_alone(&loose).unwrap(), "a file found shared is made private");
        assert!(!owners_alone(&loose).unwrap(), "and then there is nothing to change");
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
