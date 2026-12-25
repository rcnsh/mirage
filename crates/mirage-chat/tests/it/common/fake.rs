//! A fake `claude` or `codex`: a shell script that records each call and plays back what the test gives it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Records each call (argv, stdin, cwd, environment) in `calls/<n>/`, plays the `script` file its own way and exits
/// with the code in `code`; with a `gated` file it first waits for `open` to exist. The test can change the files
/// between turns.
pub struct FakeClient {
    pub dir: PathBuf,
    program: PathBuf,
}

pub struct Call {
    pub argv: Vec<String>,
    pub stdin: String,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    /// The call's own folder, with whatever else the fake left there.
    pub dir: PathBuf,
}

impl Call {
    pub fn arg_after(&self, flag: &str) -> Option<&str> {
        let i = self.argv.iter().position(|a| a == flag)?;
        self.argv.get(i + 1).map(String::as_str)
    }
}

impl FakeClient {
    /// `first` runs before a call is recorded, and `play` once it is, past the gate. In both `$d` is the fake's folder;
    /// in `play`, `$i` is the call's number and `$c` its folder.
    pub fn new(dir: &Path, name: &str, first: &str, play: &str) -> FakeClient {
        let dir = dir.join("fake");
        std::fs::create_dir_all(dir.join("calls")).unwrap();
        let script = format!(
            r#"#!/bin/sh
d="{}"
{first}
i=0; while ! mkdir "$d/calls/$i" 2>/dev/null; do i=$((i+1)); done
c="$d/calls/$i"
printf '%s\0' "$@" > "$c/argv"
pwd -P > "$c/cwd"
env > "$c/env"
cat > "$c/stdin"
touch "$c/started"
if [ -e "$d/gated" ]; then while [ ! -e "$d/open" ]; do sleep 0.02; done; fi
touch "$c/let_on"
{play}
exit $(cat "$d/code")
"#,
            dir.display()
        );
        let program = dir.join(name);
        std::fs::write(&program, script).unwrap();
        make_executable(&program);
        FakeClient { dir, program }
    }

    pub fn program(&self) -> String {
        self.program.display().to_string()
    }

    pub fn plays(&self, script: impl AsRef<[u8]>, code: i32) {
        std::fs::write(self.dir.join("script"), script).unwrap();
        std::fs::write(self.dir.join("code"), code.to_string()).unwrap();
    }

    pub fn gate(&self) {
        std::fs::write(self.dir.join("gated"), "").unwrap();
    }

    pub fn open(&self) {
        std::fs::write(self.dir.join("open"), "").unwrap();
    }

    /// Opens the gate, and says whether the first call was still there to go through it.
    pub async fn outlived_its_turn(&self) -> bool {
        self.open();
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.dir.join("calls/0/let_on").exists()
    }

    fn started(&self) -> impl Iterator<Item = PathBuf> {
        (0..).map(|i| self.dir.join(format!("calls/{i}"))).take_while(|call| call.join("started").exists())
    }

    pub async fn wait_started(&self, calls: usize) {
        for _ in 0..500 {
            if self.started().count() == calls {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} was started {} times, not {calls}", self.program(), self.started().count());
    }

    pub fn calls(&self) -> Vec<Call> {
        self.started()
            .map(|dir| {
                let kept = |what: &str| std::fs::read_to_string(dir.join(what)).unwrap();
                Call {
                    argv: kept("argv").split_terminator('\0').map(str::to_owned).collect(),
                    stdin: kept("stdin"),
                    cwd: kept("cwd").trim().into(),
                    env: kept("env").lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect(),
                    dir,
                }
            })
            .collect()
    }
}

pub fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// What an engine starts its client from: a shell whose home, `dir`, holds nothing of either client's.
pub fn shell(dir: &Path) -> HashMap<String, String> {
    HashMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default()), ("HOME".to_owned(), dir.display().to_string())])
}

/// The connection a chat's turn runs its client on.
pub fn session(chat: &str, node: &str) -> String {
    format!("chat-{chat}-{node}")
}
