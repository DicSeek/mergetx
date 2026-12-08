//! No shell commands; child groups are terminated on timeout and output overflow.
use command_group::{CommandGroup, GroupChild};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Limits {
    pub timeout_secs: u64,
    pub max_output_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout_secs: 180,
            max_output_bytes: 8 * 1024 * 1024,
        }
    }
}
#[derive(Debug)]
pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub elapsed_ms: u128,
}
struct ChildGuard(GroupChild);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn capture(
    mut reader: impl Read,
    limit: usize,
    exceeded: Arc<AtomicBool>,
) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let len = reader.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        let take = len.min(limit.saturating_sub(data.len()));
        data.extend_from_slice(&buffer[..take]);
        if take < len {
            exceeded.store(true, Ordering::SeqCst);
        }
    }
    Ok(data)
}

pub fn run(
    program: &str,
    args: &[&str],
    cwd: &Path,
    envs: &[(&str, &str)],
    input: Option<&[u8]>,
    limits: &Limits,
) -> Result<Output, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Preserve toolchain/OS essentials, exclude arbitrary agent credentials and
    // compiler wrappers injected through the parent environment.
    for name in [
        "PATH",
        "Path",
        "SYSTEMROOT",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "TMPDIR",
        "HOME",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
        "NUMBER_OF_PROCESSORS",
        "PATHEXT",
        "COMSPEC",
        "INCLUDE",
        "LIB",
        "LIBPATH",
        "VCToolsInstallDir",
        "WindowsSdkDir",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for (name, value) in envs {
        command.env(name, value);
    }
    let started = Instant::now();
    let mut child = ChildGuard(
        command
            .group_spawn()
            .map_err(|e| format!("spawn {program}: {e}"))?,
    );
    let stdout = child.0.inner().stdout.take().ok_or("missing stdout pipe")?;
    let stderr = child.0.inner().stderr.take().ok_or("missing stderr pipe")?;
    let stdin = child.0.inner().stdin.take().ok_or("missing stdin pipe")?;
    let exceeded = Arc::new(AtomicBool::new(false));
    thread::scope(|scope| {
        let overflow = exceeded.clone();
        let limit = limits.max_output_bytes;
        let out = scope.spawn(move || capture(stdout, limit, overflow));
        let overflow = exceeded.clone();
        let err = scope.spawn(move || capture(stderr, limit, overflow));
        let writer = scope.spawn(move || {
            let mut stdin = stdin;
            if let Some(bytes) = input {
                stdin.write_all(bytes)?;
            }
            Ok::<_, std::io::Error>(())
        });
        let mut failure = None;
        let status = loop {
            if exceeded.load(Ordering::SeqCst) {
                failure = Some("output_limit_exceeded (output truncated)".to_owned());
                let _ = child.0.kill();
                break child.0.wait().map_err(|e| e.to_string())?;
            }
            if started.elapsed() >= Duration::from_secs(limits.timeout_secs) {
                failure = Some("process_timeout".into());
                let _ = child.0.kill();
                break child.0.wait().map_err(|e| e.to_string())?;
            }
            if let Some(status) = child.0.try_wait().map_err(|e| e.to_string())? {
                let _ = child.0.kill();
                break status;
            }
            thread::sleep(Duration::from_millis(10));
        };
        let stdout = out
            .join()
            .map_err(|_| "stdout reader panicked")?
            .map_err(|e| e.to_string())?;
        let stderr = err
            .join()
            .map_err(|_| "stderr reader panicked")?
            .map_err(|e| e.to_string())?;
        let write_result = writer.join().map_err(|_| "stdin writer panicked")?;
        if let Some(failure) = failure {
            return Err(failure);
        }
        if exceeded.load(Ordering::SeqCst) || stdout.len() + stderr.len() > limits.max_output_bytes
        {
            return Err("output_limit_exceeded (output truncated)".into());
        }
        if status.success() {
            write_result.map_err(|e| e.to_string())?;
        }
        Ok(Output {
            success: status.success(),
            stdout,
            stderr,
            elapsed_ms: started.elapsed().as_millis(),
        })
    })
}
