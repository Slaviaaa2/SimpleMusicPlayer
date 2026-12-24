use std::ffi::OsStr;
use std::fmt;
use std::path::Path;
use std::process::Stdio;

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub struct ExternalProcessResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug)]
pub enum RunError {
    Cancelled,
    Io(std::io::Error),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Cancelled => write!(f, "the process was cancelled"),
            RunError::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RunError {}

#[derive(Default)]
pub struct ExternalProcessRunner;

impl ExternalProcessRunner {
    pub fn new() -> Self {
        Self
    }

    pub async fn run<I, S>(
        &self,
        program: &str,
        args: I,
        working_directory: Option<&Path>,
        cancellation: &CancellationToken,
    ) -> Result<ExternalProcessResult, RunError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Some(dir) = working_directory {
            command.current_dir(dir);
        }

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        // Its own process group, so cancellation can reach the grandchildren.
        #[cfg(unix)]
        command.process_group(0);

        let mut child = command.spawn().map_err(RunError::Io)?;
        let mut tree = ProcessTree { pid: child.id() };

        let mut stdout_pipe = child.stdout.take().expect("stdout was piped");
        let mut stderr_pipe = child.stderr.take().expect("stderr was piped");

        let stdout_task = tokio::spawn(async move {
            let mut buf = String::new();
            let _ = stdout_pipe.read_to_string(&mut buf).await;
            buf
        });
        let stderr_task = tokio::spawn(async move {
            let mut buf = String::new();
            let _ = stderr_pipe.read_to_string(&mut buf).await;
            buf
        });

        tokio::select! {
            status = child.wait() => {
                tree.pid = None;
                let status = status.map_err(RunError::Io)?;
                let stdout = stdout_task.await.unwrap_or_default();
                let stderr = stderr_task.await.unwrap_or_default();
                Ok(ExternalProcessResult {
                    exit_code: status.code().unwrap_or(-1),
                    stdout,
                    stderr,
                })
            }
            _ = cancellation.cancelled() => {
                drop(tree);
                let _ = child.kill().await;
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                Err(RunError::Cancelled)
            }
        }
    }
}

/// Kills the process unless it has finished, including when `run` itself is
/// dropped because the application is exiting.
struct ProcessTree {
    pid: Option<u32>,
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            kill_tree(pid);
        }
    }
}

/// Best-effort tree-kill, important because yt-dlp spawns ffmpeg as a
/// child process, which would otherwise be orphaned on cancellation.
#[cfg(windows)]
fn kill_tree(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(unix)]
fn kill_tree(pid: u32) {
    if let Some(group) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    const SHELL: [&str; 2] = ["cmd", "/C"];
    #[cfg(unix)]
    const SHELL: [&str; 2] = ["sh", "-c"];

    #[tokio::test]
    async fn captures_stdout_and_exit_code() {
        let result = ExternalProcessRunner::new()
            .run(SHELL[0], [SHELL[1], "echo hello"], None, &CancellationToken::new())
            .await
            .expect("process should run");

        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout.trim(), "hello");
    }

    #[tokio::test]
    async fn cancellation_stops_a_long_running_process() {
        let script = if cfg!(windows) {
            "ping -n 30 127.0.0.1"
        } else {
            "sleep 30"
        };
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let result = ExternalProcessRunner::new()
            .run(SHELL[0], [SHELL[1], script], None, &cancellation)
            .await;

        assert!(matches!(result, Err(RunError::Cancelled)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_the_run_kills_the_process() {
        let marker = std::env::temp_dir().join(format!("smp-playback-drop-{}", std::process::id()));
        let script = format!("sleep 1; touch '{}'", marker.display());
        let runner = ExternalProcessRunner::new();
        let cancellation = CancellationToken::new();
        let run = runner.run("sh", ["-c", script.as_str()], None, &cancellation);
        let _ = tokio::time::timeout(std::time::Duration::from_millis(200), run).await;

        tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
        assert!(!marker.exists());
    }

    /// yt-dlp runs ffmpeg as a child. If that survived, it would keep the
    /// output pipes open and `run` would not return until it finished.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_also_stops_grandchildren() {
        let cancellation = CancellationToken::new();
        let canceller = cancellation.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            canceller.cancel();
        });

        let runner = ExternalProcessRunner::new();
        let run = runner.run("sh", ["-c", "sleep 30 & wait"], None, &cancellation);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), run).await;

        assert!(matches!(result, Ok(Err(RunError::Cancelled))));
    }
}
