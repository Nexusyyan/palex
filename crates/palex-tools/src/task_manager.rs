//! Bounded asynchronous shell command runner streaming stdout/stderr chunks via
//! [`TaskStreamEvent`] with timeout enforcement, cancellation, and clean child
//! process termination (zero zombie processes).

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use palex_plugin_api::{PluginError, TaskStreamEvent};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Default maximum combined stdout/stderr payload emitted per task (64 KiB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Default command execution timeout (30 seconds).
pub const DEFAULT_TASK_TIMEOUT: Duration = Duration::from_secs(30);

const READ_CHUNK_SIZE: usize = 4096;

/// Configuration controlling [`StreamTaskManager`] bounds and timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamTaskConfig {
    pub max_output_bytes: usize,
    pub timeout: Duration,
}

impl Default for StreamTaskConfig {
    fn default() -> Self {
        Self {
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            timeout: DEFAULT_TASK_TIMEOUT,
        }
    }
}

struct RunningTask {
    cancel: CancellationToken,
    join: JoinHandle<()>,
}

/// Manages bounded inline streaming shell commands with cancellation and
/// full shutdown cleanup.
#[derive(Clone)]
pub struct StreamTaskManager {
    config: StreamTaskConfig,
    tasks: Arc<Mutex<HashMap<String, RunningTask>>>,
}

impl std::fmt::Debug for StreamTaskManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamTaskManager")
            .field("config", &self.config)
            .field("active_tasks", &self.active_task_count())
            .finish()
    }
}

impl Default for StreamTaskManager {
    fn default() -> Self {
        Self::new(StreamTaskConfig::default())
    }
}

impl StreamTaskManager {
    /// Creates a new `StreamTaskManager` with the given limits.
    pub fn new(config: StreamTaskConfig) -> Self {
        Self {
            config: StreamTaskConfig {
                max_output_bytes: config.max_output_bytes.max(256),
                timeout: if config.timeout.is_zero() {
                    DEFAULT_TASK_TIMEOUT
                } else {
                    config.timeout
                },
            },
            tasks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns the number of currently active streaming tasks.
    pub fn active_task_count(&self) -> usize {
        self.tasks.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// Spawns `command` in the OS shell and streams stdout/stderr events to `on_event`.
    ///
    /// Returns the newly assigned `task_id` immediately.
    pub fn start_command<F>(
        &self,
        command: String,
        cwd: Option<String>,
        on_event: F,
    ) -> Result<String, PluginError>
    where
        F: Fn(TaskStreamEvent) + Send + Sync + 'static,
    {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err(PluginError::InvalidInput(
                "shell command must not be empty".to_string(),
            ));
        }

        let task_id = Uuid::new_v4().to_string();
        let mut cmd = build_shell_command(trimmed, cwd.as_deref());
        let mut child = cmd.spawn().map_err(|e| {
            PluginError::Execution(format!("failed to spawn shell command: {e}"))
        })?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let cancel = CancellationToken::new();
        let cancel_worker = cancel.clone();
        let tasks_ref = Arc::clone(&self.tasks);
        let task_id_worker = task_id.clone();
        let max_bytes = self.config.max_output_bytes;
        let timeout = self.config.timeout;
        let on_event: Arc<dyn Fn(TaskStreamEvent) + Send + Sync> = Arc::new(on_event);
        let cmd_owned = trimmed.to_string();

        let join = tokio::spawn(async move {
            run_stream_task(
                task_id_worker.clone(),
                cmd_owned,
                cwd,
                child,
                stdout,
                stderr,
                cancel_worker,
                max_bytes,
                timeout,
                on_event,
            )
            .await;

            if let Ok(mut guard) = tasks_ref.lock() {
                guard.remove(&task_id_worker);
            }
        });

        if let Ok(mut guard) = self.tasks.lock() {
            guard.insert(task_id.clone(), RunningTask { cancel, join });
        }

        Ok(task_id)
    }

    /// Cancels a running task by `task_id`, terminating its child process cleanly.
    ///
    /// Returns `true` if a live task with `task_id` was found.
    pub async fn cancel_task(&self, task_id: &str) -> bool {
        let removed = self
            .tasks
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(task_id));

        if let Some(handle) = removed {
            handle.cancel.cancel();
            let _ = handle.join.await;
            true
        } else {
            false
        }
    }

    /// Cancels and reaps all active streaming tasks during application shutdown.
    pub async fn shutdown_all(&self) {
        let drained: Vec<RunningTask> = self
            .tasks
            .lock()
            .ok()
            .map(|mut guard| guard.drain().map(|(_, v)| v).collect())
            .unwrap_or_default();

        for task in &drained {
            task.cancel.cancel();
        }
        for task in drained {
            let _ = task.join.await;
        }
    }
}

fn build_shell_command(command: &str, cwd: Option<&str>) -> Command {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = if Path::new("/bin/zsh").exists() {
            let mut zsh = Command::new("/bin/zsh");
            zsh.args(["-lc", command]);
            zsh
        } else {
            let mut sh = Command::new("/bin/sh");
            sh.args(["-c", command]);
            sh
        };
        // Isolate child into its own process group so cancelling kills descendants cleanly.
        c.process_group(0);
        c
    };

    #[cfg(windows)]
    let mut cmd = {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut ps = Command::new("powershell.exe");
        ps.args([
            "-NoProfile",
            "-NonInteractive",
            "-InputFormat",
            "None",
            "-OutputFormat",
            "Text",
            "-Command",
            command,
        ]);
        ps.creation_flags(CREATE_NO_WINDOW);
        ps
    };

    if let Some(dir) = cwd
        && !dir.trim().is_empty()
        && Path::new(dir).is_dir()
    {
        cmd.current_dir(dir);
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    cmd
}

#[allow(clippy::too_many_arguments)]
async fn run_stream_task(
    task_id: String,
    command: String,
    cwd: Option<String>,
    mut child: Child,
    stdout: Option<tokio::process::ChildStdout>,
    stderr: Option<tokio::process::ChildStderr>,
    cancel: CancellationToken,
    max_bytes: usize,
    timeout: Duration,
    on_event: Arc<dyn Fn(TaskStreamEvent) + Send + Sync>,
) {
    let started = Instant::now();
    let total_bytes = Arc::new(AtomicUsize::new(0));
    let truncated = Arc::new(AtomicBool::new(false));

    let stdout_handle = stdout.map(|reader| {
        tokio::spawn(pump_stream(
            reader,
            "stdout",
            task_id.clone(),
            command.clone(),
            cwd.clone(),
            max_bytes,
            Arc::clone(&total_bytes),
            Arc::clone(&truncated),
            Arc::clone(&on_event),
        ))
    });

    let stderr_handle = stderr.map(|reader| {
        tokio::spawn(pump_stream(
            reader,
            "stderr",
            task_id.clone(),
            command.clone(),
            cwd.clone(),
            max_bytes,
            Arc::clone(&total_bytes),
            Arc::clone(&truncated),
            Arc::clone(&on_event),
        ))
    });

    enum Outcome {
        Exited(Option<i32>),
        Cancelled,
        TimedOut,
        WaitError(String),
    }

    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);

    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            terminate_child_tree(&mut child).await;
            Outcome::Cancelled
        }
        _ = &mut sleep => {
            terminate_child_tree(&mut child).await;
            Outcome::TimedOut
        }
        status = child.wait() => {
            match status {
                Ok(exit) => Outcome::Exited(exit.code()),
                Err(err) => Outcome::WaitError(err.to_string()),
            }
        }
    };

    match outcome {
        Outcome::Exited(exit_code) => {
            if let Some(h) = stdout_handle {
                let _ = h.await;
            }
            if let Some(h) = stderr_handle {
                let _ = h.await;
            }
            on_event(TaskStreamEvent {
                task_id,
                command,
                cwd,
                chunk: String::new(),
                stream: "stdout".to_string(),
                done: true,
                exit_code,
                duration_ms: Some(started.elapsed().as_millis() as u64),
            });
        }
        Outcome::Cancelled => {
            if let Some(h) = stdout_handle {
                h.abort();
            }
            if let Some(h) = stderr_handle {
                h.abort();
            }
            on_event(TaskStreamEvent {
                task_id,
                command,
                cwd,
                chunk: "\n[cancelled]\n".to_string(),
                stream: "stderr".to_string(),
                done: true,
                exit_code: None,
                duration_ms: Some(started.elapsed().as_millis() as u64),
            });
        }
        Outcome::TimedOut => {
            if let Some(h) = stdout_handle {
                h.abort();
            }
            if let Some(h) = stderr_handle {
                h.abort();
            }
            on_event(TaskStreamEvent {
                task_id,
                command,
                cwd,
                chunk: format!("\n[timed out after {}s]\n", timeout.as_secs().max(1)),
                stream: "stderr".to_string(),
                done: true,
                exit_code: None,
                duration_ms: Some(started.elapsed().as_millis() as u64),
            });
        }
        Outcome::WaitError(err) => {
            if let Some(h) = stdout_handle {
                h.abort();
            }
            if let Some(h) = stderr_handle {
                h.abort();
            }
            on_event(TaskStreamEvent {
                task_id,
                command,
                cwd,
                chunk: format!("\n[process error: {err}]\n"),
                stream: "stderr".to_string(),
                done: true,
                exit_code: None,
                duration_ms: Some(started.elapsed().as_millis() as u64),
            });
        }
    }
}

async fn terminate_child_tree(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // Kill the entire child process group (`-pid`) so grandchildren like `sleep` exit cleanly.
        let _ = std::process::Command::new("/bin/kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[allow(clippy::too_many_arguments)]
async fn pump_stream<R>(
    mut reader: R,
    stream_name: &'static str,
    task_id: String,
    command: String,
    cwd: Option<String>,
    max_bytes: usize,
    total_bytes: Arc<AtomicUsize>,
    truncated: Arc<AtomicBool>,
    on_event: Arc<dyn Fn(TaskStreamEvent) + Send + Sync>,
) where
    R: AsyncRead + Unpin,
{
    let mut buf = [0u8; READ_CHUNK_SIZE];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let prev = total_bytes.fetch_add(n, Ordering::AcqRel);
                if prev >= max_bytes {
                    if !truncated.swap(true, Ordering::AcqRel) {
                        on_event(TaskStreamEvent {
                            task_id: task_id.clone(),
                            command: command.clone(),
                            cwd: cwd.clone(),
                            chunk: format!(
                                "\n[output truncated at {} KiB]\n",
                                max_bytes / 1024
                            ),
                            stream: "stderr".to_string(),
                            done: false,
                            exit_code: None,
                            duration_ms: None,
                        });
                    }
                    // Continue draining pipe without buffering so the child never deadlocks.
                    continue;
                }

                let allowed = (max_bytes - prev).min(n);
                let chunk = String::from_utf8_lossy(&buf[..allowed]).into_owned();
                if !chunk.is_empty() {
                    on_event(TaskStreamEvent {
                        task_id: task_id.clone(),
                        command: command.clone(),
                        cwd: cwd.clone(),
                        chunk,
                        stream: stream_name.to_string(),
                        done: false,
                        exit_code: None,
                        duration_ms: None,
                    });
                }

                if allowed < n && !truncated.swap(true, Ordering::AcqRel) {
                    on_event(TaskStreamEvent {
                        task_id: task_id.clone(),
                        command: command.clone(),
                        cwd: cwd.clone(),
                        chunk: format!(
                            "\n[output truncated at {} KiB]\n",
                            max_bytes / 1024
                        ),
                        stream: "stderr".to_string(),
                        done: false,
                        exit_code: None,
                        duration_ms: None,
                    });
                }
            }
            Err(_) => break,
        }
    }
}
