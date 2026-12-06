//! Subprocess execution helpers with timeouts, headless audio env setup, and testability.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn combined(&self) -> String {
        match (self.stdout.trim(), self.stderr.trim()) {
            ("", e) => e.to_string(),
            (o, "") => o.to_string(),
            (o, e) => format!("{o}\n{e}"),
        }
    }
}

pub trait CmdRunner: Send + Sync {
    fn run(&self, program: &str, args: &[&str], timeout_secs: u64) -> Result<CmdOutput, String>;

    fn spawn_detached(
        &self,
        program: &str,
        args: &[&str],
        log_path: Option<&str>,
    ) -> Result<u32, String>;
}

/// Real OS process runner that injects PipeWire/D-Bus session environment variables
/// when running inside non-interactive SSH sessions.
pub struct SystemRunner;

pub fn audio_env_vars() -> HashMap<String, String> {
    let mut env = HashMap::new();
    let uid = unsafe_uid();
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{uid}"));
    let dbus = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .unwrap_or_else(|_| format!("unix:path={runtime}/bus"));
    env.insert("XDG_RUNTIME_DIR".to_string(), runtime);
    env.insert("DBUS_SESSION_BUS_ADDRESS".to_string(), dbus);
    env
}

fn unsafe_uid() -> String {
    // Query effective UID via /proc/self/status on Linux or `id -u` fallback.
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:")
                && let Some(euid) = rest.split_whitespace().nth(1)
            {
                return euid.to_string();
            }
        }
    }
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "1000".to_string())
}

impl CmdRunner for SystemRunner {
    fn run(&self, program: &str, args: &[&str], timeout_secs: u64) -> Result<CmdOutput, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .envs(audio_env_vars())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to run `{program}`: {e}"))?;

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();

        let out_handle = thread::spawn(move || {
            let mut buf = String::new();
            if let Some(ref mut r) = stdout_pipe {
                let _ = r.read_to_string(&mut buf);
            }
            buf
        });
        let err_handle = thread::spawn(move || {
            let mut buf = String::new();
            if let Some(ref mut r) = stderr_pipe {
                let _ = r.read_to_string(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(format!("`{program}` timed out after {timeout_secs}s"));
                    }
                    thread::sleep(Duration::from_millis(40));
                }
                Err(e) => break Err(format!("wait error on `{program}`: {e}")),
            }
        };

        let stdout = out_handle.join().unwrap_or_default();
        let stderr = err_handle.join().unwrap_or_default();

        match status {
            Ok(st) => Ok(CmdOutput {
                code: st.code().unwrap_or(-1),
                stdout,
                stderr,
            }),
            Err(msg) => Err(if stderr.trim().is_empty() {
                msg
            } else {
                format!("{msg}: {}", stderr.trim())
            }),
        }
    }

    fn spawn_detached(
        &self,
        program: &str,
        args: &[&str],
        log_path: Option<&str>,
    ) -> Result<u32, String> {
        let stdout_cfg = match log_path {
            Some(path) => {
                let f = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(path)
                    .map_err(|e| format!("failed to open log `{path}`: {e}"))?;
                Stdio::from(f)
            }
            None => Stdio::null(),
        };
        let stderr_cfg = match log_path {
            Some(path) => {
                let f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|e| format!("failed to open log `{path}`: {e}"))?;
                Stdio::from(f)
            }
            None => Stdio::null(),
        };

        let mut cmd = if Path::new("/usr/bin/setsid").exists() {
            let mut c = Command::new("/usr/bin/setsid");
            c.arg(program).args(args);
            c
        } else {
            let mut c = Command::new(program);
            c.args(args);
            c
        };
        cmd.envs(audio_env_vars())
            .stdin(Stdio::null())
            .stdout(stdout_cfg)
            .stderr(stderr_cfg);

        // Fallback new process group when /usr/bin/setsid is absent (e.g., macOS tests).
        cmd.process_group(0);

        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn `{program}`: {e}"))?;
        Ok(child.id())
    }
}
