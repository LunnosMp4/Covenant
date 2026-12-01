//! Startup flags, logging and the `--bench-startup` report.
//!
//! Flags mirror the README:
//!
//! ```text
//! --user-data <dir>   override the userData directory (same as COVENANT_USER_DATA)
//! --bench-startup     print time-to-first-frame and RSS, then exit
//! --trace <filter>    tracing filter, e.g. --trace covenant_ai=debug
//! -h, --help          print the usage
//! ```

use std::fmt;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::{json, Value};

/// Printed by `--help` and on a bad flag.
pub const USAGE: &str = "\
Covenant — native command bar

Usage: covenant [options]

Options:
  --user-data <dir>   Override the user data directory (same as COVENANT_USER_DATA)
  --bench-startup     Print time-to-first-frame and RSS as JSON, then exit
  --trace <filter>    tracing filter (e.g. --trace covenant=debug)
  -h, --help          Print this help and exit";

/// Parsed command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupOptions {
    /// `--user-data`: overrides `COVENANT_USER_DATA` and the platform default.
    pub user_data: Option<PathBuf>,
    /// `--bench-startup`.
    pub bench_startup: bool,
    /// `--trace`.
    pub trace: Option<String>,
    /// `-h` / `--help`.
    pub help: bool,
}

/// Why the command line could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgError {
    /// A flag needs a value.
    MissingValue(&'static str),
    /// Unknown flag or stray argument.
    Unknown(String),
}

impl fmt::Display for ArgError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgError::MissingValue(flag) => write!(formatter, "{flag} needs a value"),
            ArgError::Unknown(argument) => write!(formatter, "unknown argument: {argument}"),
        }
    }
}

impl std::error::Error for ArgError {}

/// Parses the arguments after the program name.
pub fn parse_args<I>(args: I) -> Result<StartupOptions, ArgError>
where
    I: IntoIterator<Item = String>,
{
    let mut options = StartupOptions::default();
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--bench-startup" => options.bench_startup = true,
            "-h" | "--help" => options.help = true,
            "--user-data" => {
                let value = args.next().ok_or(ArgError::MissingValue("--user-data"))?;
                options.user_data = Some(non_empty_path(value)?);
            }
            "--trace" => {
                let value = args.next().ok_or(ArgError::MissingValue("--trace"))?;
                options.trace = Some(non_empty(value, "--trace")?);
            }
            _ => {
                if let Some(value) = argument.strip_prefix("--user-data=") {
                    options.user_data = Some(non_empty_path(value.to_string())?);
                } else if let Some(value) = argument.strip_prefix("--trace=") {
                    options.trace = Some(non_empty(value.to_string(), "--trace")?);
                } else {
                    return Err(ArgError::Unknown(argument));
                }
            }
        }
    }
    Ok(options)
}

fn non_empty(value: String, flag: &'static str) -> Result<String, ArgError> {
    let trimmed = value.trim().to_string();
    if trimmed.is_empty() {
        return Err(ArgError::MissingValue(flag));
    }
    Ok(trimmed)
}

fn non_empty_path(value: String) -> Result<PathBuf, ArgError> {
    let trimmed = non_empty(value, "--user-data")?;
    Ok(PathBuf::from(trimmed))
}

/// Initializes `tracing-subscriber` once.
///
/// An invalid filter is ignored (the default `covenant=info` wins) instead of
/// aborting the app: a bad `--trace` must never prevent the window from
/// opening.
pub fn init_tracing(filter: Option<&str>) {
    let env_filter = filter
        .and_then(|raw| tracing_subscriber::EnvFilter::try_new(raw).ok())
        .or_else(|| tracing_subscriber::EnvFilter::try_new("covenant=info,slint=warn").ok())
        .unwrap_or_default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_target(true)
        .with_writer(std::io::stderr);
    // Already initialized by a test harness or a second call: ignore.
    let _ = subscriber.try_init();
}

/// `VmRSS` from `/proc/self/status`, in bytes.
///
/// TODO(platform): macOS needs `mach_task_basic_info` and Windows
/// `GetProcessMemoryInfo`, both FFI calls that belong in
/// `covenant-platform` (this crate forbids `unsafe`).
#[allow(clippy::let_and_return)] // the `let` carries the `cfg` for non-Linux hosts
pub fn read_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    let value = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| parse_vm_rss(&status));
    #[cfg(not(target_os = "linux"))]
    let value = None;
    value
}

/// Parses a `/proc/self/status` document (separated for testing).
pub fn parse_vm_rss(status: &str) -> Option<u64> {
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("VmRSS:") else {
            continue;
        };
        let kilobytes: u64 = rest.split_whitespace().next()?.parse().ok()?;
        return Some(kilobytes.saturating_mul(1024));
    }
    None
}

/// Builds the `--bench-startup` JSON document.
///
/// `started` is captured at the top of `main`; `boot` after the window and the
/// bus exist. `first_frame_ms` is measured when the renderer reports its first
/// frame (or after the fallback timer for backends without a notifier).
pub fn bench_report(started: Instant, boot: Instant, rss: Option<u64>) -> Value {
    let first_frame_ms = millis(started.elapsed());
    let boot_ms = millis(boot.duration_since(started));
    json!({
        "event": "startup",
        "firstFrameMs": round2(first_frame_ms),
        "bootMs": round2(boot_ms),
        "rssBytes": rss,
        "rssMib": rss.map(|bytes| round2(bytes as f64 / (1024.0 * 1024.0))),
        "version": env!("CARGO_PKG_VERSION"),
        "backend": std::env::var("SLINT_BACKEND").unwrap_or_else(|_| "winit-femtovg".to_string()),
    })
}

fn millis(duration: std::time::Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn defaults_are_all_off() {
        let options = parse_args(args(&[])).expect("parse");
        assert_eq!(options, StartupOptions::default());
    }

    #[test]
    fn every_flag_parses_in_both_forms() {
        let options = parse_args(args(&[
            "--user-data",
            "/tmp/covenant",
            "--bench-startup",
            "--trace",
            "covenant=debug",
        ]))
        .expect("parse");
        assert_eq!(options.user_data, Some(PathBuf::from("/tmp/covenant")));
        assert!(options.bench_startup);
        assert_eq!(options.trace.as_deref(), Some("covenant=debug"));

        let inline =
            parse_args(args(&["--user-data=/tmp/other", "--trace=slint=warn"])).expect("parse");
        assert_eq!(inline.user_data, Some(PathBuf::from("/tmp/other")));
        assert_eq!(inline.trace.as_deref(), Some("slint=warn"));
    }

    #[test]
    fn help_wins_without_a_window() {
        let options = parse_args(args(&["--help"])).expect("parse");
        assert!(options.help);
        assert!(USAGE.contains("--bench-startup"));
    }

    #[test]
    fn missing_values_are_reported() {
        assert_eq!(
            parse_args(args(&["--user-data"])),
            Err(ArgError::MissingValue("--user-data"))
        );
        assert_eq!(
            parse_args(args(&["--trace", "  "])),
            Err(ArgError::MissingValue("--trace"))
        );
        assert_eq!(
            parse_args(args(&["--user-data="])),
            Err(ArgError::MissingValue("--user-data"))
        );
    }

    #[test]
    fn unknown_arguments_are_rejected() {
        assert_eq!(
            parse_args(args(&["--nope"])),
            Err(ArgError::Unknown("--nope".into()))
        );
        assert!(parse_args(args(&["stray"]))
            .expect_err("stray argument")
            .to_string()
            .contains("stray"));
    }

    #[test]
    fn rss_is_parsed_from_proc_status() {
        let status = "Name:\tcovenant\nVmPeak:\t 100000 kB\nVmRSS:\t  20480 kB\nThreads:\t9\n";
        assert_eq!(parse_vm_rss(status), Some(20_480 * 1024));
        assert_eq!(parse_vm_rss("Name:\tcovenant\n"), None);
        assert_eq!(parse_vm_rss("VmRSS: nope kB"), None);
    }

    #[test]
    fn bench_json_has_the_documented_fields() {
        let started = Instant::now();
        let report = bench_report(started, started, Some(42 * 1024 * 1024));
        assert_eq!(report["event"], "startup");
        assert!(report["firstFrameMs"].is_number());
        assert!(report["bootMs"].is_number());
        assert_eq!(report["rssBytes"], 42 * 1024 * 1024);
        assert_eq!(report["rssMib"], 42.0);
        assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));

        let without_rss = bench_report(started, started, None);
        assert!(without_rss["rssBytes"].is_null());
        assert!(without_rss["rssMib"].is_null());
    }
}
