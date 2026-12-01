//! PTY-backed shell sessions and terminal grid snapshots.
//!
//! Ported from `src/main/terminalManager.ts` (`node-pty` spawn/write/resize/
//! kill) and the xterm-side grid the Electron renderer used to draw. Sessions
//! are wrapped behind [`PtyFactory`] / [`PtyHandle`] so the poll loop, tests and
//! future backends (ConPTY alternatives, SSH) do not depend on `portable-pty`
//! directly:
//!
//! ```text
//! PtySession::spawn(&NativePtyFactory, &spec)
//!   -> reader thread -> mpsc channel -> PtyEvent::Output(bytes)
//! ```
//!
//! [`terminal_grid_snapshot`] turns an accumulated byte stream into rows and
//! cells with colors and cursor position using [`vt100`], which keeps the
//! renderer independent from a web terminal emulator.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use portable_pty::{
    native_pty_system, CommandBuilder, MasterPty, PtyPair, PtySize as PortablePtySize, PtySystem,
};
use serde::{Deserialize, Serialize};

use covenant_core::terminal::{
    sanitize_terminal_cols, sanitize_terminal_rows, DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS,
};

/// PTY read buffer size (8 KiB, same order as the node-pty stream chunks).
pub const PTY_READ_BUFFER: usize = 8_192;

/// Why a PTY operation failed.
#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    #[error("failed to open the PTY: {0}")]
    Open(String),
    #[error("failed to spawn the shell: {0}")]
    Spawn(String),
    #[error("the PTY reader thread could not start: {0}")]
    Thread(String),
    #[error("the terminal session is closed")]
    Closed,
    #[error("timed out waiting for PTY output")]
    Timeout,
    #[error("the PTY reader disconnected")]
    Disconnected,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Clamped terminal dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self {
            cols: DEFAULT_TERMINAL_COLS,
            rows: DEFAULT_TERMINAL_ROWS,
        }
    }
}

impl TerminalSize {
    pub const fn new(cols: u16, rows: u16) -> Self {
        Self { cols, rows }
    }

    /// Applies the shared 20..=400 × 5..=200 bounds.
    pub fn clamped(cols: u16, rows: u16) -> Self {
        Self {
            cols: sanitize_terminal_cols(Some(f64::from(cols))),
            rows: sanitize_terminal_rows(Some(f64::from(rows))),
        }
    }
}

/// Everything needed to spawn one shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub size: TerminalSize,
}

impl ShellSpec {
    pub fn new(program: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: Vec::new(),
            size: TerminalSize::default(),
        }
    }

    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn with_size(mut self, size: TerminalSize) -> Self {
        self.size = TerminalSize::clamped(size.cols, size.rows);
        self
    }
}

/// Shell used when the user has no preferred one.
///
/// Windows prefers `pwsh`/`powershell` (matching the Electron candidate list)
/// then `COMSPEC`/`cmd.exe`; macOS prefers `/bin/zsh`; other Unix systems use
/// `$SHELL`, then `/bin/bash`, then `/bin/sh`.
pub fn default_shell_program() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(comspec) = std::env::var_os("COMSPEC") {
            if !comspec.is_empty() {
                return PathBuf::from(comspec);
            }
        }
        return PathBuf::from("cmd.exe");
    }
    #[cfg(not(target_os = "windows"))]
    {
        #[cfg(target_os = "macos")]
        {
            for candidate in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
                if Path::new(candidate).is_file() {
                    return PathBuf::from(candidate);
                }
            }
        }
        if let Some(shell) = std::env::var_os("SHELL") {
            let shell = PathBuf::from(shell);
            if shell.is_file() {
                return shell;
            }
        }
        for candidate in ["/bin/bash", "/bin/sh"] {
            if Path::new(candidate).is_file() {
                return PathBuf::from(candidate);
            }
        }
        PathBuf::from("/bin/sh")
    }
}

/// Default working directory: the launch cwd, then the home directory.
pub fn default_cwd() -> PathBuf {
    std::env::current_dir()
        .ok()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn shell_args(program: &Path) -> Vec<String> {
    if cfg!(windows) {
        let name = program
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.starts_with("pwsh") || name.starts_with("powershell") {
            return vec!["-NoLogo".to_string()];
        }
    }
    Vec::new()
}

fn shell_env(program: &Path) -> Vec<(String, String)> {
    let mut env = vec![("TERM".to_string(), "xterm-256color".to_string())];
    if let Some(shell) = program.to_str() {
        env.push(("SHELL".to_string(), shell.to_string()));
    }
    if let Ok(lang) = std::env::var("LANG") {
        if !lang.is_empty() {
            env.push(("LANG".to_string(), lang));
        }
    }
    env
}

/// Default shell spec for the current user.
pub fn default_shell_spec() -> ShellSpec {
    let program = default_shell_program();
    let args = shell_args(&program);
    let mut spec = ShellSpec::new(program, default_cwd()).with_args(args);
    spec.env = shell_env(&spec.program);
    spec
}

/// A live PTY handle, abstracted so tests can supply a fake.
pub trait PtyHandle: Send {
    fn pid(&self) -> Option<u32>;
    fn write(&mut self, data: &[u8]) -> Result<(), PtyError>;
    fn resize(&mut self, size: TerminalSize) -> Result<(), PtyError>;
    fn kill(&mut self) -> Result<(), PtyError>;
    fn take_reader(&mut self) -> Result<Box<dyn Read + Send>, PtyError>;
}

/// Backend that opens PTYs.
pub trait PtyFactory: Send + Sync {
    fn spawn(&self, spec: &ShellSpec) -> Result<Box<dyn PtyHandle>, PtyError>;
}

/// One event produced by the reader thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyEvent {
    Output(Vec<u8>),
    Closed,
    Error(String),
}

struct NativePtyHandle {
    master: Box<dyn MasterPty + Send>,
    writer: Option<Box<dyn Write + Send>>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    size: TerminalSize,
}

impl PtyHandle for NativePtyHandle {
    fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    fn write(&mut self, data: &[u8]) -> Result<(), PtyError> {
        let writer = self.writer.as_mut().ok_or(PtyError::Closed)?;
        writer.write_all(data)?;
        writer.flush()?;
        Ok(())
    }

    fn resize(&mut self, size: TerminalSize) -> Result<(), PtyError> {
        let size = TerminalSize::clamped(size.cols, size.rows);
        self.master
            .resize(PortablePtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| PtyError::Spawn(error.to_string()))?;
        self.size = size;
        Ok(())
    }

    fn kill(&mut self) -> Result<(), PtyError> {
        self.child
            .kill()
            .map_err(|error| PtyError::Spawn(error.to_string()))
    }

    fn take_reader(&mut self) -> Result<Box<dyn Read + Send>, PtyError> {
        self.master
            .try_clone_reader()
            .map_err(|error| PtyError::Open(error.to_string()))
    }
}

/// `portable-pty` implementation used by the desktop app.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativePtyFactory;

impl PtyFactory for NativePtyFactory {
    fn spawn(&self, spec: &ShellSpec) -> Result<Box<dyn PtyHandle>, PtyError> {
        let size = TerminalSize::clamped(spec.size.cols, spec.size.rows);
        let pty_system = native_pty_system();
        let pair: PtyPair = pty_system
            .openpty(PortablePtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| PtyError::Open(error.to_string()))?;
        let PtyPair { slave, master } = pair;

        let mut command = CommandBuilder::new(spec.program.as_os_str());
        command.args(spec.args.iter().map(String::as_str));
        command.cwd(spec.cwd.as_os_str());
        for (key, value) in &spec.env {
            command.env(key.as_str(), value.as_str());
        }

        let child = slave
            .spawn_command(command)
            .map_err(|error| PtyError::Spawn(error.to_string()))?;
        // The parent must not keep the slave side open, otherwise the master
        // never observes EOF when the shell exits.
        drop(slave);

        let writer = master
            .take_writer()
            .map_err(|error| PtyError::Spawn(error.to_string()))?;
        Ok(Box::new(NativePtyHandle {
            master,
            writer: Some(writer),
            child,
            size,
        }))
    }
}

fn reader_loop(mut reader: Box<dyn Read + Send>, sender: Sender<PtyEvent>) {
    let mut buffer = [0u8; PTY_READ_BUFFER];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let chunk = buffer[..count].to_vec();
                if sender.send(PtyEvent::Output(chunk)).is_err() {
                    return;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                let _ = sender.send(PtyEvent::Error(error.to_string()));
                break;
            }
        }
    }
    let _ = sender.send(PtyEvent::Closed);
}

/// One PTY session with a background reader feeding a channel.
pub struct PtySession {
    handle: Box<dyn PtyHandle>,
    events: Receiver<PtyEvent>,
    reader_thread: Option<JoinHandle<()>>,
    size: TerminalSize,
    closed: bool,
}

impl PtySession {
    /// Spawns through a backend and starts the reader thread.
    pub fn spawn(factory: &dyn PtyFactory, spec: &ShellSpec) -> Result<Self, PtyError> {
        let mut handle = factory.spawn(spec)?;
        let reader = handle.take_reader()?;
        let pid = handle.pid().unwrap_or(0);
        let (sender, events) = mpsc::channel();
        let reader_thread = match thread::Builder::new()
            .name(format!("covenant-pty-{pid}"))
            .spawn(move || reader_loop(reader, sender))
        {
            Ok(thread) => thread,
            Err(error) => {
                let _ = handle.kill();
                return Err(PtyError::Thread(error.to_string()));
            }
        };
        Ok(Self {
            handle,
            events,
            reader_thread: Some(reader_thread),
            size: TerminalSize::clamped(spec.size.cols, spec.size.rows),
            closed: false,
        })
    }

    /// Convenience constructor for the native backend.
    pub fn spawn_native(spec: &ShellSpec) -> Result<Self, PtyError> {
        Self::spawn(&NativePtyFactory, spec)
    }

    pub fn pid(&self) -> Option<u32> {
        self.handle.pid()
    }

    pub fn size(&self) -> TerminalSize {
        self.size
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Writes raw bytes (keystrokes or a wrapped command line).
    pub fn write(&mut self, data: &[u8]) -> Result<(), PtyError> {
        if self.closed {
            return Err(PtyError::Closed);
        }
        self.handle.write(data)
    }

    /// Writes a command line plus the configured `\r` terminator.
    pub fn write_line(&mut self, line: &str) -> Result<(), PtyError> {
        let mut data = Vec::with_capacity(line.len() + 1);
        data.extend_from_slice(line.as_bytes());
        data.push(b'\r');
        self.write(&data)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), PtyError> {
        if self.closed {
            return Err(PtyError::Closed);
        }
        let size = TerminalSize::clamped(cols, rows);
        self.handle.resize(size)?;
        self.size = size;
        Ok(())
    }

    /// Terminates the shell. Idempotent; the reader thread drains on its own.
    pub fn kill(&mut self) -> Result<(), PtyError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.handle.kill()
    }

    /// Non-blocking event read. A disconnected channel reports `Closed` once.
    pub fn try_recv(&mut self) -> Option<PtyEvent> {
        match self.events.try_recv() {
            Ok(event) => {
                if matches!(&event, PtyEvent::Closed) {
                    self.closed = true;
                }
                Some(event)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                if self.closed {
                    None
                } else {
                    self.closed = true;
                    Some(PtyEvent::Closed)
                }
            }
        }
    }

    /// Blocking event read with a timeout.
    pub fn recv_timeout(&mut self, timeout: Duration) -> Result<PtyEvent, PtyError> {
        if self.closed {
            return Err(PtyError::Closed);
        }
        match self.events.recv_timeout(timeout) {
            Ok(event) => {
                if matches!(&event, PtyEvent::Closed) {
                    self.closed = true;
                }
                Ok(event)
            }
            Err(RecvTimeoutError::Timeout) => Err(PtyError::Timeout),
            Err(RecvTimeoutError::Disconnected) => {
                self.closed = true;
                Err(PtyError::Disconnected)
            }
        }
    }

    /// Joins the reader thread (after the shell has exited).
    pub fn join_reader(&mut self) -> Result<(), PtyError> {
        match self.reader_thread.take() {
            Some(thread) => thread
                .join()
                .map_err(|_| PtyError::Thread("the PTY reader thread panicked".to_string())),
            None => Ok(()),
        }
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.handle.kill();
        }
        // Never join here: a blocked PTY read would freeze the UI thread.
    }
}

// ── Grid snapshot ────────────────────────────────────────────────────────────

/// Cell color in the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GridColor {
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl From<vt100::Color> for GridColor {
    fn from(color: vt100::Color) -> Self {
        match color {
            vt100::Color::Default => GridColor::Default,
            vt100::Color::Idx(index) => GridColor::Indexed(index),
            vt100::Color::Rgb(red, green, blue) => GridColor::Rgb(red, green, blue),
        }
    }
}

/// One resolved cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridCell {
    pub text: String,
    pub fg: GridColor,
    pub bg: GridColor,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

impl Default for GridCell {
    fn default() -> Self {
        Self {
            text: " ".to_string(),
            fg: GridColor::Default,
            bg: GridColor::Default,
            bold: false,
            italic: false,
            underline: false,
            inverse: false,
        }
    }
}

/// Rows/cells/cursor produced by [`terminal_grid_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalGrid {
    pub cols: u16,
    pub rows: u16,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub title: Option<String>,
    /// Row-major cells (`rows * cols`).
    pub cells: Vec<GridCell>,
}

impl TerminalGrid {
    pub fn cell(&self, row: u16, col: u16) -> Option<&GridCell> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        let index = usize::from(row) * usize::from(self.cols) + usize::from(col);
        self.cells.get(index)
    }

    /// Text of one row, right-trimmed.
    pub fn row_text(&self, row: u16) -> String {
        if row >= self.rows {
            return String::new();
        }
        let start = usize::from(row) * usize::from(self.cols);
        let end = start + usize::from(self.cols);
        let Some(cells) = self.cells.get(start..end) else {
            return String::new();
        };
        cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// Whole visible screen, rows joined with `\n` and right-trimmed.
    pub fn contents(&self) -> String {
        (0..self.rows)
            .map(|row| self.row_text(row))
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_string()
    }
}

/// Parses `bytes` and snapshots the visible grid.
///
/// `scrollback` is reserved for future history views; the visible screen and
/// cursor are always returned. Dimensions are clamped to at least 1 so a
/// malformed renderer size cannot panic the parser.
pub fn terminal_grid_snapshot(
    bytes: &[u8],
    cols: u16,
    rows: u16,
    scrollback: usize,
) -> TerminalGrid {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let mut parser = vt100::Parser::new(rows, cols, scrollback);
    parser.process(bytes);
    let screen = parser.screen();
    let (cursor_row, cursor_col) = screen.cursor_position();
    let mut cells = Vec::with_capacity(usize::from(rows) * usize::from(cols));
    for row in 0..rows {
        for col in 0..cols {
            let cell = match screen.cell(row, col) {
                Some(cell) => GridCell {
                    text: cell.contents(),
                    fg: cell.fgcolor().into(),
                    bg: cell.bgcolor().into(),
                    bold: cell.bold(),
                    italic: cell.italic(),
                    underline: cell.underline(),
                    inverse: cell.inverse(),
                },
                None => GridCell::default(),
            };
            cells.push(cell);
        }
    }
    let title = {
        let title = screen.title();
        if title.is_empty() {
            None
        } else {
            Some(title.to_string())
        }
    };
    TerminalGrid {
        cols,
        rows,
        cursor_row,
        cursor_col,
        title,
        cells,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct FakeState {
        written: Vec<u8>,
        resized: Vec<(u16, u16)>,
        killed: bool,
    }

    struct FakeHandle {
        state: Arc<Mutex<FakeState>>,
        reader: Option<Cursor<Vec<u8>>>,
    }

    impl PtyHandle for FakeHandle {
        fn pid(&self) -> Option<u32> {
            Some(4242)
        }

        fn write(&mut self, data: &[u8]) -> Result<(), PtyError> {
            self.state
                .lock()
                .map_err(|_| PtyError::Closed)?
                .written
                .extend_from_slice(data);
            Ok(())
        }

        fn resize(&mut self, size: TerminalSize) -> Result<(), PtyError> {
            self.state
                .lock()
                .map_err(|_| PtyError::Closed)?
                .resized
                .push((size.cols, size.rows));
            Ok(())
        }

        fn kill(&mut self) -> Result<(), PtyError> {
            self.state
                .lock()
                .map_err(|_| PtyError::Closed)?
                .killed = true;
            Ok(())
        }

        fn take_reader(&mut self) -> Result<Box<dyn Read + Send>, PtyError> {
            self.reader
                .take()
                .map(|reader| Box::new(reader) as Box<dyn Read + Send>)
                .ok_or(PtyError::Closed)
        }
    }

    struct FakeFactory {
        state: Arc<Mutex<FakeState>>,
        output: Vec<u8>,
    }

    impl PtyFactory for FakeFactory {
        fn spawn(&self, _spec: &ShellSpec) -> Result<Box<dyn PtyHandle>, PtyError> {
            Ok(Box::new(FakeHandle {
                state: Arc::clone(&self.state),
                reader: Some(Cursor::new(self.output.clone())),
            }))
        }
    }

    fn fake(output: &[u8]) -> (FakeFactory, Arc<Mutex<FakeState>>) {
        let state = Arc::new(Mutex::new(FakeState::default()));
        (
            FakeFactory {
                state: Arc::clone(&state),
                output: output.to_vec(),
            },
            state,
        )
    }

    fn spec() -> ShellSpec {
        ShellSpec::new("/bin/sh", "/tmp")
    }

    #[test]
    fn sizes_are_clamped_to_the_shared_bounds() {
        assert_eq!(
            TerminalSize::default(),
            TerminalSize::new(DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS)
        );
        assert_eq!(TerminalSize::clamped(1, 1), TerminalSize::new(20, 5));
        assert_eq!(TerminalSize::clamped(9_999, 9_999), TerminalSize::new(400, 200));
        assert_eq!(TerminalSize::clamped(120, 30), TerminalSize::new(120, 30));
    }

    #[test]
    fn shell_specs_are_immutable_builders() {
        let spec = spec()
            .with_args(["-l"])
            .with_env("FOO", "bar")
            .with_size(TerminalSize::new(1, 1));
        assert_eq!(spec.args, vec!["-l".to_string()]);
        assert_eq!(spec.env, vec![("FOO".to_string(), "bar".to_string())]);
        assert_eq!(spec.size, TerminalSize::new(20, 5));
    }

    #[test]
    fn default_shell_spec_uses_the_platform_shell() {
        let spec = default_shell_spec();
        assert!(!spec.program.as_os_str().is_empty());
        assert!(spec
            .env
            .iter()
            .any(|(key, value)| key == "TERM" && value == "xterm-256color"));
        assert_eq!(spec.size, TerminalSize::default());
        assert!(spec.cwd.is_absolute() || spec.cwd == Path::new("."));
    }

    #[test]
    fn fake_session_streams_output_and_close() {
        let (factory, _state) = fake(b"hello world");
        let mut session = PtySession::spawn(&factory, &spec()).expect("spawn");
        assert_eq!(session.pid(), Some(4242));
        let output = session
            .recv_timeout(Duration::from_secs(1))
            .expect("output");
        assert_eq!(output, PtyEvent::Output(b"hello world".to_vec()));
        let closed = session
            .recv_timeout(Duration::from_secs(1))
            .expect("closed");
        assert_eq!(closed, PtyEvent::Closed);
        assert!(session.is_closed());
        assert!(matches!(
            session.write(b"x"),
            Err(PtyError::Closed)
        ));
    }

    #[test]
    fn writing_resizing_and_killing_reach_the_backend() {
        let (factory, state) = fake(b"");
        let mut session = PtySession::spawn(&factory, &spec()).expect("spawn");
        session.write(b"ls\r").expect("write");
        session.write_line("pwd").expect("write line");
        session.resize(500, 900).expect("resize");
        session.kill().expect("kill");

        let state = state.lock().expect("state");
        assert_eq!(state.written, b"ls\rpwd\r".to_vec());
        assert_eq!(state.resized, vec![(400, 200)]);
        assert!(state.killed);
        assert!(session.is_closed());
        assert!(session.resize(80, 24).is_err());
    }

    #[test]
    fn dropping_an_open_session_kills_the_shell() {
        let (factory, state) = fake(b"");
        {
            let _session = PtySession::spawn(&factory, &spec()).expect("spawn");
        }
        assert!(state.lock().expect("state").killed);
    }

    #[test]
    fn try_recv_reports_output_then_none_after_close() {
        let (factory, _state) = fake(b"abc");
        let mut session = PtySession::spawn(&factory, &spec()).expect("spawn");
        let mut seen = Vec::new();
        for _ in 0..100 {
            while let Some(event) = session.try_recv() {
                seen.push(event);
            }
            if session.is_closed() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(seen.contains(&PtyEvent::Output(b"abc".to_vec())));
        assert!(seen.contains(&PtyEvent::Closed));
        assert_eq!(session.try_recv(), None);
    }

    #[test]
    fn grid_snapshot_reads_text_and_cursor() {
        let grid = terminal_grid_snapshot(b"hello", 10, 3, 0);
        assert_eq!(grid.cols, 10);
        assert_eq!(grid.rows, 3);
        assert_eq!(grid.cell(0, 0).map(|cell| cell.text.as_str()), Some("h"));
        assert_eq!(grid.row_text(0), "hello");
        assert_eq!(grid.cursor_row, 0);
        assert_eq!(grid.cursor_col, 5);
        assert_eq!(grid.contents(), "hello");
        assert!(grid.cell(3, 0).is_none());
    }

    #[test]
    fn grid_snapshot_keeps_colors_and_attributes() {
        let grid = terminal_grid_snapshot(b"\x1b[31;1mhi\x1b[0m", 10, 2, 0);
        let cell = grid.cell(0, 0).expect("cell");
        assert_eq!(cell.text, "h");
        assert_eq!(cell.fg, GridColor::Indexed(1));
        assert!(cell.bold);
        let reset = grid.cell(0, 2).expect("reset cell");
        assert_eq!(reset.fg, GridColor::Default);
        assert!(!reset.bold);
    }

    #[test]
    fn grid_snapshot_handles_newlines_and_titles() {
        let grid = terminal_grid_snapshot(b"ab\r\ncd", 10, 3, 0);
        assert_eq!(grid.row_text(0), "ab");
        assert_eq!(grid.row_text(1), "cd");
        assert_eq!((grid.cursor_row, grid.cursor_col), (1, 2));

        let titled = terminal_grid_snapshot(b"\x1b]0;Covenant Terminal\x07x", 10, 2, 0);
        assert_eq!(titled.title.as_deref(), Some("Covenant Terminal"));
    }

    #[test]
    fn grid_snapshot_clamps_degenerate_sizes() {
        let grid = terminal_grid_snapshot(b"x", 0, 0, 0);
        assert_eq!(grid.cols, 1);
        assert_eq!(grid.rows, 1);
        assert_eq!(grid.row_text(0), "x");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "spawns a real PTY; run with --ignored on a host with a shell"]
    fn native_factory_spawns_a_real_shell() {
        let spec = ShellSpec::new("/bin/sh", "/tmp").with_args(["-c", "printf covenant"]);
        let mut session = PtySession::spawn_native(&spec).expect("spawn");
        let mut output = Vec::new();
        loop {
            match session.recv_timeout(Duration::from_secs(5)) {
                Ok(PtyEvent::Output(chunk)) => output.extend_from_slice(&chunk),
                Ok(PtyEvent::Closed) | Err(PtyError::Closed) | Err(PtyError::Disconnected) => break,
                Ok(PtyEvent::Error(error)) => panic!("reader error: {error}"),
                Err(PtyError::Timeout) => panic!("shell timed out"),
                Err(other) => panic!("unexpected PTY error: {other}"),
            }
        }
        assert!(String::from_utf8_lossy(&output).contains("covenant"));
    }
}
