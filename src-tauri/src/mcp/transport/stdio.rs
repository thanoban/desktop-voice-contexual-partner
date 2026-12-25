//! Newline-delimited JSON-RPC over an owned child process. The executable and
//! arguments are passed directly to the OS; nothing goes through a shell.

use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;

use super::{Transport, TransportResult};
use crate::mcp::error::McpError;
use crate::mcp::jsonrpc::{self, Incoming};

const MAX_ARGS: usize = 64;
const MAX_ARG_CHARS: usize = 4096;
const MAX_SKIPPED_LINES: usize = 64;
const GRACEFUL_EXIT: Duration = Duration::from_millis(1500);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdioConfig {
    pub executable: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
}

impl StdioConfig {
    /// Executables are an absolute path to an existing file or a bare program
    /// name. Batch/script files are refused because Windows runs them via cmd.exe.
    pub fn validate(&self) -> Result<(), String> {
        let executable = self.executable.trim();
        if executable.is_empty() || executable.len() > 1024 || executable.contains('\0') {
            return Err("Enter the server executable".into());
        }
        let path = Path::new(executable);
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(extension.as_str(), "bat" | "cmd" | "ps1" | "vbs" | "wsf") {
            return Err(
                "Script launchers run through a shell; configure the interpreter executable \
                 (for example node.exe) with the script path as an argument"
                    .into(),
            );
        }
        let bare = path.components().count() == 1 && !executable.contains(['/', '\\']);
        if !bare {
            if !path.is_absolute() {
                return Err("Use an absolute executable path or a program name on PATH".into());
            }
            if !path.is_file() {
                return Err("The server executable does not exist".into());
            }
        }
        if self.args.len() > MAX_ARGS
            || self
                .args
                .iter()
                .any(|arg| arg.len() > MAX_ARG_CHARS || arg.contains('\0'))
        {
            return Err("Server arguments are too long or contain invalid characters".into());
        }
        if let Some(cwd) = &self.cwd {
            let cwd = Path::new(cwd);
            if !cwd.is_absolute() || !cwd.is_dir() {
                return Err("The working directory must be an existing absolute folder".into());
            }
        }
        Ok(())
    }
}

pub struct StdioTransport {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    buffer: Vec<u8>,
    max_message_bytes: usize,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    stderr_task: JoinHandle<()>,
    poisoned: Option<String>,
    writing: bool,
}

impl StdioTransport {
    pub fn spawn(
        config: &StdioConfig,
        max_message_bytes: usize,
        max_stderr_bytes: usize,
    ) -> Result<Self, McpError> {
        config.validate().map_err(McpError::NotSent)?;
        let mut command = Command::new(config.executable.trim());
        command
            .args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &config.cwd {
            command.current_dir(cwd);
        }
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);

        let mut child = command
            .spawn()
            .map_err(|error| McpError::NotSent(format!("could not start server: {error}")))?;
        let (Some(stdin), Some(stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.start_kill();
            return Err(McpError::NotSent("server pipes unavailable".into()));
        };

        // Keep draining stderr so a chatty server cannot block on a full pipe,
        // but retain only a bounded tail for diagnostics.
        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        let tail = Arc::clone(&stderr_tail);
        let stderr_task = tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        let Ok(mut tail) = tail.lock() else { break };
                        tail.extend_from_slice(&chunk[..read]);
                        if tail.len() > max_stderr_bytes {
                            let excess = tail.len() - max_stderr_bytes;
                            tail.drain(..excess);
                        }
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout,
            buffer: Vec::new(),
            max_message_bytes,
            stderr_tail,
            stderr_task,
            poisoned: None,
            writing: false,
        })
    }

    #[cfg(test)]
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    #[cfg(test)]
    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    fn poison(&mut self, reason: &str) {
        if self.poisoned.is_none() {
            self.poisoned = Some(reason.into());
        }
    }

    async fn write(&mut self, message: &Value) -> Result<(), McpError> {
        if let Some(reason) = &self.poisoned {
            return Err(McpError::NotSent(reason.clone()));
        }
        if self.writing {
            // A previous write was abandoned mid-frame (caller timeout), so the
            // stream framing can no longer be trusted.
            self.poison("an earlier write was interrupted");
            return Err(McpError::NotSent("an earlier write was interrupted".into()));
        }
        let mut line =
            serde_json::to_vec(message).map_err(|error| McpError::NotSent(error.to_string()))?;
        line.push(b'\n');
        self.writing = true;
        let result = match self.stdin.as_mut() {
            Some(stdin) => match stdin.write_all(&line).await {
                // The newline is the final byte, so a failed write_all never
                // delivered a complete frame.
                Err(error) => Err(McpError::NotSent(format!("write failed: {error}"))),
                Ok(()) => stdin
                    .flush()
                    .await
                    .map_err(|error| McpError::TransportClosed(format!("flush failed: {error}"))),
            },
            None => Err(McpError::NotSent("stdin closed".into())),
        };
        self.writing = false;
        if result.is_err() {
            self.poison("server input closed");
        }
        result
    }

    async fn read_frame(&mut self) -> Result<Vec<Incoming>, McpError> {
        let mut skipped = 0;
        loop {
            if let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=position).collect();
                if line.len() > self.max_message_bytes + 1 {
                    self.poison("oversized message");
                    return Err(McpError::Oversized {
                        limit: self.max_message_bytes,
                    });
                }
                let trimmed = line.trim_ascii();
                if trimmed.is_empty() {
                    continue;
                }
                match jsonrpc::parse_frame(trimmed) {
                    Ok(messages) => return Ok(messages),
                    Err(error) => {
                        // Servers must not log to stdout, but tolerate a few stray lines.
                        skipped += 1;
                        if skipped > MAX_SKIPPED_LINES {
                            return Err(error);
                        }
                        continue;
                    }
                }
            }
            if self.buffer.len() > self.max_message_bytes {
                self.poison("oversized message");
                return Err(McpError::Oversized {
                    limit: self.max_message_bytes,
                });
            }
            let mut chunk = [0u8; 8192];
            // `read` is cancellation-safe and partial frames stay in `self.buffer`,
            // so an abandoned request cannot desynchronise later reads.
            let read = match self.stdout.read(&mut chunk).await {
                Ok(read) => read,
                Err(error) => {
                    self.poison("server output failed");
                    return Err(McpError::TransportClosed(format!("read failed: {error}")));
                }
            };
            if read == 0 {
                self.poison("server exited");
                let status = match self.child.try_wait() {
                    Ok(Some(status)) => format!("server exited ({status})"),
                    _ => "server closed its output".into(),
                };
                return Err(McpError::TransportClosed(status));
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }
}

impl Transport for StdioTransport {
    fn request(&mut self, message: Value, id: u64) -> TransportResult<'_, Value> {
        async move {
            self.write(&message).await?;
            loop {
                let mut found = None;
                for incoming in self.read_frame().await? {
                    match incoming {
                        Incoming::Response {
                            id: response_id,
                            outcome,
                        } if response_id.as_u64() == Some(id) => found = Some(outcome),
                        // Late responses to abandoned requests and notifications.
                        Incoming::Response { .. } | Incoming::Notification { .. } => {}
                        Incoming::Request {
                            id: request_id,
                            method,
                        } => {
                            let reply = jsonrpc::reply_to_server_request(&request_id, &method);
                            self.write(&reply).await.map_err(|error| match error {
                                McpError::NotSent(reason) => McpError::TransportClosed(reason),
                                other => other,
                            })?;
                        }
                    }
                }
                if let Some(outcome) = found {
                    return outcome;
                }
            }
        }
        .boxed()
    }

    fn notify(&mut self, message: Value) -> TransportResult<'_, ()> {
        async move { self.write(&message).await }.boxed()
    }

    fn shutdown(&mut self) -> BoxFuture<'_, ()> {
        async move {
            // Closing stdin asks a well-behaved server to exit; otherwise kill and reap.
            self.stdin.take();
            let exited = tokio::time::timeout(GRACEFUL_EXIT, self.child.wait()).await;
            if !matches!(exited, Ok(Ok(_))) {
                let _ = self.child.kill().await;
            }
            self.stderr_task.abort();
            self.poison("shut down");
        }
        .boxed()
    }

    fn diagnostics(&self) -> Option<String> {
        let tail = self.stderr_tail.lock().ok()?;
        if tail.is_empty() {
            return None;
        }
        Some(String::from_utf8_lossy(&tail).trim().to_owned())
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        // kill_on_drop covers this too; tokio reaps the killed child in the background.
        let _ = self.child.start_kill();
        self.stderr_task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::StdioConfig;

    fn config(executable: &str) -> StdioConfig {
        StdioConfig {
            executable: executable.into(),
            args: vec![],
            cwd: None,
        }
    }

    #[test]
    fn rejects_shell_launchers_and_relative_paths() {
        assert!(config("npx.cmd").validate().is_err());
        assert!(config("C:\\tools\\server.bat").validate().is_err());
        assert!(config("..\\server.exe").validate().is_err());
        assert!(config("").validate().is_err());
        assert!(config("node").validate().is_ok());
    }

    #[test]
    fn rejects_nul_in_arguments() {
        let mut config = config("node");
        config.args.push("a\0b".into());
        assert!(config.validate().is_err());
    }
}
