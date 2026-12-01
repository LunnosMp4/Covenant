//! Pseudo-terminal sessions.
//!
//! Ported from `src/main/terminalManager.ts`. Shell selection, environment and
//! dimension clamping match the Electron app: PowerShell on Windows, `$SHELL`
//! (then zsh/bash/sh) elsewhere, `TERM=xterm-256color` and
//! `COLORTERM=truecolor`. Output is delivered raw on the reader thread; the
//! 12 ms coalescing window belongs to the app/reducer, not here.

use std::env;
use std::io::{Read, Write};
#[cfg(not(windows))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use covenant_core::terminal::{
    sanitize_terminal_cols, sanitize_terminal_rows, DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS,
    MAX_TERMINAL_COLS, MAX_TERMINAL_ROWS, MIN_TERMINAL_COLS, MIN_TERMINAL_ROWS,
};
use parking_lot::Mutex;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};

use crate::{PlatformError, Result};

/// Maximum time Drop waits for the reader/exit threads after killing the shell.
const JOIN_TIMEOUT: Duration = Duration::from_millis(500);
/// Poll granularity while waiting for a thread to finish.
const JOIN_SLICE: Duration = Duration::from_millis(10);

/// How to spawn a terminal shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyOptions {
    /// Explicit shell path; `None` uses [`default_shell`]. Empty falls back too.
    pub shell: Option<String>,
    /// Working directory; invalid/missing paths fall back to the process cwd.
    pub cwd: Option<PathBuf>,
    /// Initial columns (clamped to 20..=400).
    pub cols: u16,
    /// Initial rows (clamped to 5..=200).
    pub rows: u16,
    /// Extra environment variables, applied after the defaults.
    pub env: Vec<(String, String)>,
}

impl Default for PtyOptions {
    fn default() -> Self {
        Self {
            shell: None,
            cwd: None,
            cols: DEFAULT_TERMINAL_COLS,
            rows: DEFAULT_TERMINAL_ROWS,
            env: Vec::new(),
        }
    }
}

impl PtyOptions {
    /// `sanitizeTerminalDimension` for both axes, matching the renderer's
    /// resize path.
    pub fn sanitized_dimensions(&self) -> (u16, u16) {
        (
            sanitize_terminal_cols(Some(f64::from(self.cols))),
            sanitize_terminal_rows(Some(f64::from(self.rows))),
        )
    }
}

/// The shell a new session uses when none is configured.
///
/// * Windows: `pwsh.exe`, then `powershell.exe`, then `cmd.exe`.
/// * macOS/Linux: `$SHELL` when it exists, then `/bin/zsh`, `/bin/bash`,
///   `/bin/sh`; `/bin/sh` is the last-resort literal.
pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        for candidate in ["pwsh.exe", "powershell.exe", "cmd.exe"] {
            if let Some(found) = find_on_path(candidate) {
                return found;
            }
        }
        "powershell.exe".to_string()
    }

    #[cfg(not(windows))]
    {
        if let Some(shell) = env::var_os("SHELL") {
            let shell = PathBuf::from(shell);
            if is_executable(&shell) {
                return shell.to_string_lossy().into_owned();
            }
        }
        for candidate in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
            let path = Path::new(candidate);
            if is_executable(path) {
                return candidate.to_string();
            }
        }
        "/bin/sh".to_string()
    }
}

#[cfg(windows)]
fn find_on_path(name: &str) -> Option<String> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
        .map(|candidate| candidate.to_string_lossy().into_owned())
}

#[cfg(not(windows))]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    match std::fs::metadata(path) {
        Ok(metadata) => metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase()
}

fn shell_args(shell: &str) -> Vec<String> {
    match file_name(shell).as_str() {
        "pwsh.exe" | "powershell.exe" | "pwsh" | "powershell" => vec!["-NoLogo".to_string()],
        _ => Vec::new(),
    }
}

fn initial_cwd(options: &PtyOptions) -> Option<PathBuf> {
    if let Some(cwd) = &options.cwd {
        if cwd.is_dir() {
            return Some(cwd.clone());
        }
    }
    #[cfg(windows)]
    {
        env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
    }
    #[cfg(not(windows))]
    {
        env::current_dir().ok().filter(|path| path.is_dir())
    }
}

fn exit_code(status: &portable_pty::ExitStatus) -> i32 {
    if status.signal().is_some() {
        return -1;
    }
    i32::try_from(status.exit_code()).unwrap_or(-1)
}

/// A live PTY shell.
///
/// `PtySession` is `Send` but not `Sync`; keep it on the owning thread and use
/// the `&self` methods (`write`, `resize`, `kill`) from whichever thread owns it.
pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    pid: u32,
    shell: String,
    cwd: String,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    exit: Option<JoinHandle<()>>,
}

impl PtySession {
    /// Spawns a shell and starts the reader/exit watcher threads.
    ///
    /// `on_output` receives raw bytes exactly as the PTY produced them (UTF-8
    /// may split across chunks) and `on_exit` receives the process exit code,
    /// or `-1` when the child was terminated by a signal.
    pub fn spawn<O, X>(options: PtyOptions, on_output: O, on_exit: X) -> Result<Self>
    where
        O: Fn(Vec<u8>) + Send + 'static,
        X: Fn(i32) + Send + 'static,
    {
        let (cols, rows) = options.sanitized_dimensions();
        let shell = options
            .shell
            .as_deref()
            .map(str::trim)
            .filter(|shell| !shell.is_empty())
            .map_or_else(default_shell, str::to_string);
        let cwd = initial_cwd(&options);

        let mut command = CommandBuilder::new(&shell);
        for argument in shell_args(&shell) {
            command.arg(argument);
        }
        if let Some(cwd) = &cwd {
            command.cwd(cwd);
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        #[cfg(not(windows))]
        command.env("SHELL", &shell);
        for (key, value) in &options.env {
            if !key.trim().is_empty() {
                command.env(key, value);
            }
        }

        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| PlatformError::Pty(error.to_string()))?;

        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| PlatformError::Pty(error.to_string()))?;
        // The slave handle only needs to live until the child is spawned;
        // holding it open would keep the PTY from reporting EOF.
        drop(pair.slave);

        let reader = match pair.master.try_clone_reader() {
            Ok(reader) => reader,
            Err(error) => {
                let _ = child.kill();
                return Err(PlatformError::Pty(error.to_string()));
            }
        };
        let writer = match pair.master.take_writer() {
            Ok(writer) => writer,
            Err(error) => {
                let _ = child.kill();
                return Err(PlatformError::Pty(error.to_string()));
            }
        };
        let mut killer = child.clone_killer();
        let pid = child.process_id().unwrap_or(0);
        let cwd_label = cwd
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stop = Arc::new(AtomicBool::new(false));

        let reader_stop = Arc::clone(&stop);
        let reader_thread = thread::Builder::new()
            .name("covenant-pty-reader".to_string())
            .spawn(move || {
                let mut reader = reader;
                let mut buffer = [0u8; 8192];
                loop {
                    if reader_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            if let Some(chunk) = buffer.get(..count) {
                                on_output(chunk.to_vec());
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            })
            .map_err(|error| {
                let _ = killer.kill();
                PlatformError::Pty(error.to_string())
            })?;

        let exit_thread = thread::Builder::new()
            .name("covenant-pty-exit".to_string())
            .spawn(move || {
                let code = match child.wait() {
                    Ok(status) => exit_code(&status),
                    Err(_) => -1,
                };
                on_exit(code);
            })
            .map_err(|error| {
                let _ = killer.kill();
                PlatformError::Pty(error.to_string())
            })?;

        Ok(Self {
            master: pair.master,
            writer: Mutex::new(Some(writer)),
            killer: Mutex::new(killer),
            pid,
            shell,
            cwd: cwd_label,
            stop,
            reader: Some(reader_thread),
            exit: Some(exit_thread),
        })
    }

    /// Writes bytes to the shell's stdin.
    pub fn write(&self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut guard = self.writer.lock();
        let Some(writer) = guard.as_mut() else {
            return Err(PlatformError::Pty(
                "terminal has been shut down".to_string(),
            ));
        };
        writer
            .write_all(data)
            .and_then(|()| writer.flush())
            .map_err(|error| PlatformError::Pty(error.to_string()))
    }

    /// Resizes the PTY; dimensions are clamped before reaching the OS.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let cols = sanitize_terminal_cols(Some(f64::from(cols)));
        let rows = sanitize_terminal_rows(Some(f64::from(rows)));
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| PlatformError::Pty(error.to_string()))
    }

    /// Terminates the shell process (SIGHUP/ConPTY termination under the hood).
    pub fn kill(&self) -> Result<()> {
        self.killer
            .lock()
            .kill()
            .map_err(|error| PlatformError::Pty(error.to_string()))
    }

    /// Process id of the shell, when the backend exposes one.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Shell executable actually spawned.
    pub fn shell(&self) -> &str {
        &self.shell
    }

    /// Working directory actually used (empty when the process cwd was invalid).
    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    /// Raw PTY dimensions currently configured (`cols, rows`).
    pub fn dimensions(&self) -> (u16, u16) {
        match self.master.get_size() {
            Ok(size) => (size.cols, size.rows),
            Err(_) => (DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS),
        }
    }

    /// Kills the shell, closes stdin and waits briefly for both threads.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(writer) = self.writer.lock().take() {
            drop(writer);
        }
        if let Err(error) = self.killer.lock().kill() {
            tracing::debug!("terminal kill during shutdown failed: {error}");
        }
        join_with_timeout(self.reader.take(), JOIN_TIMEOUT);
        join_with_timeout(self.exit.take(), JOIN_TIMEOUT);
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn join_with_timeout(handle: Option<JoinHandle<()>>, timeout: Duration) {
    let Some(handle) = handle else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(JOIN_SLICE);
    }
    if handle.is_finished() && handle.join().is_err() {
        tracing::debug!("PTY worker thread panicked");
    }
}

/// Dimension bounds, exposed so settings/UI share the same constants.
pub const PTY_COL_BOUNDS: (u16, u16, u16) =
    (MIN_TERMINAL_COLS, DEFAULT_TERMINAL_COLS, MAX_TERMINAL_COLS);
/// Row bounds, exposed so settings/UI share the same constants.
pub const PTY_ROW_BOUNDS: (u16, u16, u16) =
    (MIN_TERMINAL_ROWS, DEFAULT_TERMINAL_ROWS, MAX_TERMINAL_ROWS);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn default_shell_is_never_empty() {
        let shell = default_shell();
        assert!(!shell.trim().is_empty());
        #[cfg(not(windows))]
        assert!(shell.starts_with('/'));
    }

    #[test]
    fn dimensions_are_clamped_like_the_renderer() {
        let mut options = PtyOptions::default();
        assert_eq!(
            options.sanitized_dimensions(),
            (DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS)
        );
        options.cols = 0;
        options.rows = 9_999;
        assert_eq!(
            options.sanitized_dimensions(),
            (MIN_TERMINAL_COLS, MAX_TERMINAL_ROWS)
        );
        assert_eq!(PTY_COL_BOUNDS.1, DEFAULT_TERMINAL_COLS);
        assert_eq!(PTY_ROW_BOUNDS.2, MAX_TERMINAL_ROWS);
    }

    #[test]
    fn shell_arguments_cover_powershell_only() {
        assert_eq!(
            shell_args("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
            vec!["-NoLogo"]
        );
        assert_eq!(shell_args("/usr/bin/pwsh"), vec!["-NoLogo"]);
        assert!(shell_args("/bin/bash").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn output_and_exit_are_reported() {
        let shell = Path::new("/bin/sh");
        if !is_executable(shell) {
            return;
        }
        let (output_tx, output_rx) = mpsc::channel::<Vec<u8>>();
        let (exit_tx, exit_rx) = mpsc::channel::<i32>();
        let options = PtyOptions {
            shell: Some("/bin/sh".to_string()),
            ..Default::default()
        };
        let spawned = PtySession::spawn(
            options,
            move |chunk| {
                let _ = output_tx.send(chunk);
            },
            move |code| {
                let _ = exit_tx.send(code);
            },
        );
        let Ok(mut session) = spawned else {
            return;
        };
        let _ = session.write(b"printf covenant-pty-test; exit 7\n");
        // The shell replies before exiting; collect until the exit callback.
        let mut seen = String::new();
        let mut code = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(chunk) = output_rx.recv_timeout(Duration::from_millis(100)) {
                seen.push_str(&String::from_utf8_lossy(&chunk));
            }
            if let Ok(received) = exit_rx.recv_timeout(Duration::from_millis(50)) {
                code = Some(received);
                break;
            }
        }
        while let Ok(chunk) = output_rx.try_recv() {
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
        assert!(seen.contains("covenant-pty-test"), "output: {seen:?}");
        assert_eq!(code, Some(7));
        session.shutdown();
        assert_eq!(session.dimensions(), (PTY_COL_BOUNDS.1, PTY_ROW_BOUNDS.1));
    }
}
