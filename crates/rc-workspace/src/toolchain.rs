//! Cross-platform Rust toolchain discovery and explicit component setup.
//!
//! Detection is read-only and never touches the network: it only looks at
//! `RUSTUP_HOME`, `CARGO_HOME`, `PATH`, and runs `<tool> --version` with a
//! bounded timeout. Installing `rust-analyzer` is a separate, explicit action
//! that must be triggered by the user (`rustcode setup rust-analyzer`).
//!
//! JSON shape (schema version 1) is intentionally stable so the GUI can bind
//! to it later. Every key is always present; unavailable values are `null`:
//!
//! ```json
//! {
//!   "schemaVersion": 1,
//!   "rustup": { "available": true, "path": "...", "version": "rustup 1.28.1", "error": null },
//!   "cargo": { "available": true, "path": "...", "version": "cargo 1.75.0", "error": null },
//!   "rustc": { "available": true, "path": "...", "version": "rustc 1.75.0", "error": null },
//!   "rustAnalyzer": {
//!     "available": false,
//!     "path": null,
//!     "version": null,
//!     "source": null,
//!     "managedByRustup": false,
//!     "error": null,
//!     "installCommand": "rustcode setup rust-analyzer"
//!   },
//!   "environment": { "rustupHome": null, "cargoHome": null }
//! }
//! ```

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Bumped whenever the serialized report layout changes incompatibly.
pub const TOOLCHAIN_SCHEMA_VERSION: u32 = 1;

/// Maximum time a `--version` probe may take before it is killed.
pub const DEFAULT_VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum time `rustup component add` may take before it is killed.
pub const DEFAULT_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
/// Maximum bytes captured from a child process stream.
const MAX_CAPTURE_BYTES: usize = 1024 * 1024;
/// How often a running child is polled for completion.
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Extra time allowed for pipe readers to finish after a child exits.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
/// Longest error message kept in a report.
const MAX_ERROR_CHARS: usize = 500;

const RUST_ANALYZER: &str = "rust-analyzer";
const RUST_ANALYZER_COMPONENT: &str = "rust-analyzer";

/// Where a resolved `rust-analyzer` executable came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RustAnalyzerSource {
    /// Real binary inside `RUSTUP_HOME/toolchains/<toolchain>/bin`.
    Rustup,
    /// rustup proxy inside `CARGO_HOME/bin`.
    CargoHome,
    /// Executable found on `PATH`.
    Path,
}

/// Availability, location and version of one toolchain binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolStatus {
    pub available: bool,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

impl ToolStatus {
    fn missing() -> Self {
        Self {
            available: false,
            path: None,
            version: None,
            error: None,
        }
    }
}

/// `rust-analyzer` specific status, including the explicit install hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RustAnalyzerStatus {
    pub available: bool,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub source: Option<RustAnalyzerSource>,
    /// `true` when the binary is a rustup proxy or lives under `RUSTUP_HOME`.
    pub managed_by_rustup: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub install_command: Option<String>,
}

/// Environment overrides that influenced detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolchainEnvironment {
    #[serde(default)]
    pub rustup_home: Option<PathBuf>,
    #[serde(default)]
    pub cargo_home: Option<PathBuf>,
}

/// Full toolchain report returned by [`detect_toolchain`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolchainReport {
    pub schema_version: u32,
    pub rustup: ToolStatus,
    pub cargo: ToolStatus,
    pub rustc: ToolStatus,
    pub rust_analyzer: RustAnalyzerStatus,
    pub environment: ToolchainEnvironment,
}

impl ToolchainReport {
    /// `true` when Cargo, rustc and rust-analyzer are all usable. A missing
    /// `rustup` is allowed (e.g. a distribution-packaged toolchain).
    pub fn is_healthy(&self) -> bool {
        self.cargo.available && self.rustc.available && self.rust_analyzer.available
    }
}

/// Inputs used by detection; defaults come from the process environment.
#[derive(Debug, Clone)]
pub struct DetectOptions {
    pub rustup_home: Option<PathBuf>,
    pub cargo_home: Option<PathBuf>,
    /// `PATH` value; `None` means "do not search PATH".
    pub path: Option<OsString>,
    pub version_timeout: Duration,
    pub install_timeout: Duration,
}

impl Default for DetectOptions {
    fn default() -> Self {
        Self {
            rustup_home: None,
            cargo_home: None,
            path: None,
            version_timeout: DEFAULT_VERSION_TIMEOUT,
            install_timeout: DEFAULT_INSTALL_TIMEOUT,
        }
    }
}

impl DetectOptions {
    /// Reads `RUSTUP_HOME`, `CARGO_HOME` and `PATH` from the environment.
    pub fn from_env() -> Self {
        Self {
            rustup_home: std::env::var_os("RUSTUP_HOME").map(PathBuf::from),
            cargo_home: std::env::var_os("CARGO_HOME").map(PathBuf::from),
            path: std::env::var_os("PATH"),
            ..Self::default()
        }
    }
}

/// Errors produced while probing or installing toolchain components.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ToolchainError {
    /// `rustup` is required for explicit installation but was not found.
    #[error(
        "rustup was not found on PATH or in CARGO_HOME/bin.\n\
         Install Rust from https://rustup.rs (or set RUSTUP_HOME/CARGO_HOME), \
         then re-run `rustcode setup rust-analyzer`."
    )]
    RustupMissing,
    /// A child process could not be started or polled.
    #[error("failed to run `{program}`: {message}")]
    CommandFailed { program: String, message: String },
    /// A child process exceeded its time budget and was killed.
    #[error("`{program}` did not finish within {seconds} seconds and was stopped")]
    Timeout { program: String, seconds: u64 },
    /// `rustup component add` exited unsuccessfully.
    #[error("`rustup component add {component}` failed ({status}).\n{details}")]
    InstallFailed {
        component: String,
        status: String,
        details: String,
    },
}

/// Result of an explicit `rustup component add` invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallSummary {
    pub command: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Detects the toolchain using the current process environment.
pub fn detect_toolchain() -> ToolchainReport {
    detect_toolchain_with(&DetectOptions::from_env())
}

/// Detects the toolchain using explicit options (useful for tests and embedders).
pub fn detect_toolchain_with(options: &DetectOptions) -> ToolchainReport {
    let rustup = probe_tool(
        find_tool(options, "rustup"),
        &["--version"],
        options.version_timeout,
    );
    let cargo = probe_tool(
        find_tool(options, "cargo"),
        &["--version"],
        options.version_timeout,
    );
    let rustc = probe_tool(
        find_tool(options, "rustc"),
        &["--version"],
        options.version_timeout,
    );
    let rust_analyzer = detect_rust_analyzer(options);

    ToolchainReport {
        schema_version: TOOLCHAIN_SCHEMA_VERSION,
        rustup,
        cargo,
        rustc,
        rust_analyzer,
        environment: ToolchainEnvironment {
            rustup_home: options.rustup_home.clone(),
            cargo_home: options.cargo_home.clone(),
        },
    }
}

/// Installs the `rust-analyzer` component through rustup.
///
/// This is the only install path in the crate and it is never called during
/// editor startup; the CLI only invokes it for the explicit
/// `rustcode setup rust-analyzer` command.
pub fn install_rust_analyzer() -> Result<InstallSummary, ToolchainError> {
    install_rust_analyzer_with(&DetectOptions::from_env())
}

/// Installs `rust-analyzer` using explicit detection options.
pub fn install_rust_analyzer_with(
    options: &DetectOptions,
) -> Result<InstallSummary, ToolchainError> {
    let rustup = find_tool(options, "rustup").ok_or(ToolchainError::RustupMissing)?;
    install_component(&rustup, RUST_ANALYZER_COMPONENT, options.install_timeout)
}

/// Runs `<rustup> component add <component>` with a bounded timeout.
///
/// Low-level helper exposed for tests and embedders; prefer
/// [`install_rust_analyzer`].
pub fn install_component(
    rustup: &Path,
    component: &str,
    timeout: Duration,
) -> Result<InstallSummary, ToolchainError> {
    let args = ["component", "add", component];
    let output = run_command(rustup, &args, timeout)?;
    let status_text = match output.status {
        Some(status) => status.to_string(),
        None => "no exit status".to_string(),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let success = output
        .status
        .as_ref()
        .map(ExitStatus::success)
        .unwrap_or(false);
    if !success {
        let mut details = stderr;
        if details.is_empty() {
            details = stdout;
        }
        if details.is_empty() {
            details = "no output was produced".to_string();
        }
        return Err(ToolchainError::InstallFailed {
            component: component.to_string(),
            status: status_text,
            details: truncate(&details, MAX_ERROR_CHARS),
        });
    }
    Ok(InstallSummary {
        command: format!("{} component add {}", rustup.display(), component),
        exit_code: output.status.as_ref().and_then(ExitStatus::code),
        stdout,
        stderr,
    })
}

/// Finds `name` in `CARGO_HOME/bin` (when configured) and then on `PATH`.
pub fn find_tool(options: &DetectOptions, name: &str) -> Option<PathBuf> {
    let cargo_bin = options.cargo_home.as_ref().map(|home| home.join("bin"));
    find_tool_in(name, cargo_bin, options.path.as_ref())
}

/// Finds `name` in an optional preferred directory and an optional `PATH`.
fn find_tool_in(
    name: &str,
    preferred: Option<PathBuf>,
    path: Option<&OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = preferred {
        if let Some(found) = find_in_dirs(name, std::iter::once(dir)) {
            return Some(found);
        }
    }
    let path = path?;
    find_in_dirs(
        name,
        std::env::split_paths(path).filter(|dir| !dir.as_os_str().is_empty()),
    )
}

/// Finds the real `name` binary inside `RUSTUP_HOME/toolchains/*/bin`,
/// preferring a stable toolchain. Does not spawn processes.
pub fn find_in_rustup_home(rustup_home: &Path, name: &str) -> Option<PathBuf> {
    find_in_dirs(name, toolchain_bin_dirs(&rustup_home.join("toolchains")))
}

/// Returns the first matching executable from `dirs`, honoring platform
/// executable suffixes. Empty directory entries are skipped so the current
/// directory is never searched implicitly.
pub fn find_in_dirs<I>(name: &str, dirs: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
{
    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for candidate in executable_candidates(name) {
            let path = dir.join(candidate);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// Returns the first non-empty, trimmed line of a `--version` output.
pub fn version_line(output: &str) -> Option<String> {
    output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| truncate(line, 200))
}

/// Extracts the first `major.minor.patch` token from arbitrary version text.
pub fn parse_semver(text: &str) -> Option<String> {
    let bytes: Vec<char> = text.chars().collect();
    let mut start = None;
    for (index, ch) in bytes.iter().enumerate() {
        if ch.is_ascii_digit() && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric()) {
            start = Some(index);
            break;
        }
    }
    let start = start?;
    let mut end = start;
    let mut dots = 0usize;
    while end < bytes.len() {
        let ch = bytes[end];
        if ch.is_ascii_digit() {
            end += 1;
        } else if ch == '.' && end + 1 < bytes.len() && bytes[end + 1].is_ascii_digit() {
            dots += 1;
            end += 1;
        } else {
            break;
        }
    }
    (dots >= 2).then(|| bytes[start..end].iter().collect())
}

fn toolchain_bin_dirs(toolchains: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(toolchains) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path().join("bin"))
        .filter(|dir| dir.is_dir())
        .collect();
    // Stable sort keeps alphabetical order inside each preference group.
    dirs.sort_by_key(|dir| {
        if dir
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("stable")
        {
            0
        } else {
            1
        }
    });
    dirs
}

fn executable_candidates(name: &str) -> Vec<String> {
    if cfg!(windows) {
        // Only spawn real executables; never .bat/.cmd files found via PATHEXT.
        vec![format!("{name}.exe"), format!("{name}.com")]
    } else {
        vec![name.to_string()]
    }
}

fn detect_rust_analyzer(options: &DetectOptions) -> RustAnalyzerStatus {
    let mut candidates: Vec<(PathBuf, RustAnalyzerSource)> = Vec::new();
    if let Some(home) = &options.rustup_home {
        if let Some(path) = find_in_rustup_home(home, RUST_ANALYZER) {
            candidates.push((path, RustAnalyzerSource::Rustup));
        }
    }
    if let Some(home) = &options.cargo_home {
        if let Some(path) = find_in_dirs(RUST_ANALYZER, std::iter::once(home.join("bin"))) {
            candidates.push((path, RustAnalyzerSource::CargoHome));
        }
    }
    if let Some(path) = find_tool_in(RUST_ANALYZER, None, options.path.as_ref()) {
        candidates.push((path, RustAnalyzerSource::Path));
    }
    candidates.dedup_by(|a, b| a.0 == b.0);

    let mut last_failure: Option<(PathBuf, RustAnalyzerSource, String)> = None;
    for (path, source) in candidates {
        match run_command(&path, &["--version"], options.version_timeout) {
            Ok(output)
                if output
                    .status
                    .as_ref()
                    .map(ExitStatus::success)
                    .unwrap_or(false) =>
            {
                return RustAnalyzerStatus {
                    available: true,
                    path: Some(path),
                    version: version_line(&String::from_utf8_lossy(&output.stdout))
                        .or_else(|| version_line(&String::from_utf8_lossy(&output.stderr))),
                    source: Some(source),
                    managed_by_rustup: source != RustAnalyzerSource::Path,
                    error: None,
                    install_command: None,
                };
            }
            Ok(output) => {
                last_failure = Some((path, source, failure_detail(&output)));
            }
            Err(error) => {
                last_failure = Some((path, source, error.to_string()));
            }
        }
    }

    let (path, source, error) = match last_failure {
        Some((path, source, error)) => (Some(path), Some(source), Some(error)),
        None => (None, None, None),
    };
    RustAnalyzerStatus {
        available: false,
        path,
        version: None,
        source,
        managed_by_rustup: source
            .map(|s| s != RustAnalyzerSource::Path)
            .unwrap_or(false),
        error,
        install_command: Some("rustcode setup rust-analyzer".to_string()),
    }
}

fn probe_tool(path: Option<PathBuf>, args: &[&str], timeout: Duration) -> ToolStatus {
    let Some(path) = path else {
        return ToolStatus::missing();
    };
    match run_command(&path, args, timeout) {
        Ok(output)
            if output
                .status
                .as_ref()
                .map(ExitStatus::success)
                .unwrap_or(false) =>
        {
            ToolStatus {
                available: true,
                path: Some(path),
                version: version_line(&String::from_utf8_lossy(&output.stdout))
                    .or_else(|| version_line(&String::from_utf8_lossy(&output.stderr))),
                error: None,
            }
        }
        Ok(output) => ToolStatus {
            available: false,
            path: Some(path),
            version: None,
            error: Some(failure_detail(&output)),
        },
        Err(error) => ToolStatus {
            available: false,
            path: Some(path),
            version: None,
            error: Some(error.to_string()),
        },
    }
}

fn failure_detail(output: &CommandOutput) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stderr.trim().is_empty() {
        return truncate(stderr.trim(), MAX_ERROR_CHARS);
    }
    if !stdout.trim().is_empty() {
        return truncate(stdout.trim(), MAX_ERROR_CHARS);
    }
    match output.status {
        Some(status) => format!("exited with {status}"),
        None => "was stopped before it could finish".to_string(),
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push_str("...");
    truncated
}

struct CommandOutput {
    status: Option<ExitStatus>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs a program with captured output, `stdin` closed, and a hard timeout.
///
/// The child is polled instead of blocking forever; on timeout it is killed.
/// Captured output is capped so a misbehaving tool cannot exhaust memory.
fn run_command(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<CommandOutput, ToolchainError> {
    let program_text = program.display().to_string();
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command
        .spawn()
        .map_err(|error| ToolchainError::CommandFailed {
            program: program_text.clone(),
            message: error.to_string(),
        })?;
    let stdout_rx = spawn_reader(child.stdout.take());
    let stderr_rx = spawn_reader(child.stderr.take());

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ToolchainError::CommandFailed {
                    program: program_text,
                    message: error.to_string(),
                });
            }
        }
    };

    // Drain remaining pipe data; readers finish once the pipes close. A
    // descendant holding the pipe open cannot block us past DRAIN_TIMEOUT.
    let stdout = drain_reader(stdout_rx, DRAIN_TIMEOUT);
    let stderr = drain_reader(stderr_rx, DRAIN_TIMEOUT);

    if status.is_none() {
        return Err(ToolchainError::Timeout {
            program: program_text,
            seconds: timeout.as_secs().max(1),
        });
    }
    Ok(CommandOutput {
        status,
        stdout,
        stderr,
    })
}

fn spawn_reader<R: Read + Send + 'static>(reader: Option<R>) -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    if let Some(mut reader) = reader {
        thread::spawn(move || {
            let _ = sender.send(read_limited(&mut reader, MAX_CAPTURE_BYTES));
        });
    }
    receiver
}

fn drain_reader(receiver: Receiver<Vec<u8>>, timeout: Duration) -> Vec<u8> {
    receiver.recv_timeout(timeout).unwrap_or_default()
}

fn read_limited(reader: &mut impl Read, limit: usize) -> Vec<u8> {
    let mut captured = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                let remaining = limit.saturating_sub(captured.len());
                let take = count.min(remaining);
                captured.extend_from_slice(&chunk[..take]);
            }
        }
    }
    captured
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "rustcode-toolchain-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn touch(path: &Path) {
        std::fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
    }

    #[test]
    fn find_in_dirs_prefers_first_directory_and_skips_empty_entries() {
        let root = temp_dir("find");
        let first = root.join("first");
        let second = root.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        touch(&second.join(executable_candidates("cargo")[0].clone()));

        assert_eq!(
            find_in_dirs("cargo", [PathBuf::new(), first.clone(), second.clone()]),
            Some(second.join(executable_candidates("cargo")[0].clone()))
        );
        assert_eq!(find_in_dirs("missing", [first, second]), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn find_in_rustup_home_prefers_stable_toolchain() {
        let root = temp_dir("rustup-home");
        let stable = root.join("toolchains/stable-x86_64-unknown-linux-gnu/bin");
        let nightly = root.join("toolchains/nightly-x86_64-unknown-linux-gnu/bin");
        std::fs::create_dir_all(&stable).unwrap();
        std::fs::create_dir_all(&nightly).unwrap();
        let name = executable_candidates(RUST_ANALYZER)[0].clone();
        touch(&stable.join(&name));
        touch(&nightly.join(&name));

        let found = find_in_rustup_home(&root, RUST_ANALYZER).unwrap();
        assert!(found.to_string_lossy().contains("stable"), "{found:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn find_in_rustup_home_ignores_missing_directory() {
        assert_eq!(
            find_in_rustup_home(Path::new("/nonexistent"), RUST_ANALYZER),
            None
        );
    }

    #[test]
    fn version_line_returns_first_non_empty_trimmed_line() {
        assert_eq!(
            version_line("rustup 1.28.1 (abc 2024-01-01)\ninfo: more\n"),
            Some("rustup 1.28.1 (abc 2024-01-01)".to_string())
        );
        assert_eq!(
            version_line("\n\n  cargo 1.75.0  \n"),
            Some("cargo 1.75.0".into())
        );
        assert_eq!(version_line(""), None);
    }

    #[test]
    fn parse_semver_extracts_version_numbers() {
        assert_eq!(
            parse_semver("rustc 1.75.0 (82e1608df 2023-12-21)"),
            Some("1.75.0".into())
        );
        assert_eq!(
            parse_semver("rust-analyzer 0.3.2118-standalone"),
            Some("0.3.2118".into())
        );
        assert_eq!(parse_semver("no version here"), None);
    }

    #[test]
    fn detect_with_no_paths_reports_everything_missing() {
        let empty_path = if cfg!(windows) { ";" } else { ":" };
        let options = DetectOptions {
            path: Some(OsString::from(empty_path)),
            ..DetectOptions::default()
        };
        let report = detect_toolchain_with(&options);
        assert!(!report.is_healthy());
        assert!(!report.rustup.available);
        assert!(!report.cargo.available);
        assert!(!report.rustc.available);
        assert!(!report.rust_analyzer.available);
        assert_eq!(
            report.rust_analyzer.install_command.as_deref(),
            Some("rustcode setup rust-analyzer")
        );
    }

    #[test]
    fn report_serializes_stable_camel_case_fields() {
        let options = DetectOptions::default();
        let report = detect_toolchain_with(&options);
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["schemaVersion"], json!(1));
        assert_eq!(value["rustup"]["available"], json!(false));
        assert_eq!(value["rustAnalyzer"]["available"], json!(false));
        assert_eq!(
            value["rustAnalyzer"]["installCommand"],
            json!("rustcode setup rust-analyzer")
        );
        assert_eq!(value["rustAnalyzer"]["managedByRustup"], json!(false));
        assert!(value["environment"]["rustupHome"].is_null());
        // Keys are always present so the GUI can bind to a stable shape.
        for key in ["path", "version", "error"] {
            assert!(value["rustup"].get(key).is_some(), "missing rustup.{key}");
            assert!(
                value["rustAnalyzer"].get(key).is_some(),
                "missing rustAnalyzer.{key}"
            );
        }
        assert!(value["environment"].get("cargoHome").is_some());
    }

    #[test]
    fn installing_without_rustup_is_an_actionable_error() {
        let empty_path = if cfg!(windows) { ";" } else { ":" };
        let options = DetectOptions {
            path: Some(OsString::from(empty_path)),
            ..DetectOptions::default()
        };
        let error = install_rust_analyzer_with(&options).unwrap_err();
        assert_eq!(error, ToolchainError::RustupMissing);
        assert!(error.to_string().contains("rustup.rs"));
    }

    #[test]
    fn install_component_reports_spawn_failure_without_running_rustup() {
        let missing = Path::new("definitely-not-a-real-rustup-binary");
        let error =
            install_component(missing, "rust-analyzer", Duration::from_secs(1)).unwrap_err();
        assert!(matches!(error, ToolchainError::CommandFailed { .. }));
    }

    #[test]
    fn read_limited_caps_captured_bytes() {
        let data = vec![b'x'; 100_000];
        let mut cursor = std::io::Cursor::new(data);
        let captured = read_limited(&mut cursor, 1_000);
        assert_eq!(captured.len(), 1_000);
    }
}
