use std::process::{Command, Stdio};
use std::io::Read;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::sync::OnceLock;
use crate::elevation::{
    child_process_ids, execute_in_terminal, process_identity, ElevationMode, ElevationState, TerminalExecutionError,
    TerminalInteraction,
};

#[derive(Debug, Clone)]
pub enum CommandExecutionError {
    InteractionRequired,
    Cancelled,
    TimedOut,
    Failed(String),
}

impl CommandExecutionError {
    pub fn message(&self) -> String {
        match self {
            Self::InteractionRequired => "ALFS_SILENT_AUTH_EXPIRED".to_string(),
            Self::Cancelled => "Interactive Terminal operation was cancelled".to_string(),
            Self::TimedOut => "Interactive Terminal operation timed out".to_string(),
            Self::Failed(message) => message.clone(),
        }
    }
}

/// Match actual unlock failures, not incidental mentions of encrypted disks,
/// passwords, or LUKS in informational output. Shared by native and Terminal paths.
pub(crate) fn is_unlock_failure(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "encryption unlock failed", "no key available", "wrong key", "incorrect key",
        "incorrect passphrase", "incorrect password", "bad password", "decryption failed",
        "failed to decrypt", "cannot decrypt", "failed to unlock", "key load error",
        "zfs load-key failed", "failed to load zfs key", "failed to load encryption key",
        "passphrase is required", "passphrase required", "password is required",
        "encryption key is required", "encryption key not loaded", "key must be loaded",
    ].iter().any(|pattern| lower.lines().any(|line| {
        !line.contains("administrator") && !line.contains("sudo:") && line.contains(pattern)
    }))
}

/// Sanitize error output to avoid exposing sensitive system details
/// Logs the full error for debugging but returns a user-friendly message
fn sanitize_error(stdout: &str, stderr: &str) -> String {
    // Log full details for debugging
    if !stdout.is_empty() || !stderr.is_empty() {
        log::debug!("Command failed - stdout: {}, stderr: {}", stdout, stderr);
    }

    // Check for common error patterns and return user-friendly messages
    let combined = format!("{}\n{}", stdout, stderr);

    if combined.contains("not mounted") {
        return "Filesystem is not mounted".to_string();
    }
    if combined.contains("No such file") {
        return "A required file or device could not be found - check logs for details".to_string();
    }
    if combined.contains("Permission denied") {
        return "Permission denied - try running with administrator privileges".to_string();
    }
    if combined.contains("Execution blocked") || combined.contains("does not have Admin rights") {
        return "Administrator elevation was blocked by system policy".to_string();
    }
    if combined.contains("Device busy") || combined.contains("resource busy") {
        return "Device is busy - close any applications using it and try again".to_string();
    }
    if combined.contains("Invalid argument") {
        return "Invalid operation or unsupported filesystem".to_string();
    }
    if combined.contains("No space left") {
        return "No space left on device".to_string();
    }
    if combined.contains("Read-only") {
        return "Filesystem is read-only".to_string();
    }

    if is_unlock_failure(&combined) {
        return "Encryption unlock failed - incorrect credentials or unable to load encryption key".to_string();
    }

    // For anylinuxfs-specific errors, extract the message after "Error:"
    if let Some(pos) = combined.find("Error:") {
        let error_msg = combined[pos + 6..].trim();
        // Take first line only, limit length
        let first_line = error_msg.lines().next().unwrap_or(error_msg);
        if first_line.len() <= 200 {
            return first_line.to_string();
        }
    }

    // Generic fallback - don't expose raw output
    "Operation failed - check logs for details".to_string()
}

/// Common locations to search for anylinuxfs
const SEARCH_PATHS: &[&str] = &[
    "/opt/homebrew/bin/anylinuxfs",
    "/usr/local/bin/anylinuxfs",
    "/usr/bin/anylinuxfs",
];

/// Cached path to anylinuxfs binary
static ANYLINUXFS_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Find anylinuxfs in PATH or common locations
fn find_anylinuxfs() -> Option<PathBuf> {
    // First check ANYLINUXFS_PATH environment variable
    if let Ok(env_path) = std::env::var("ANYLINUXFS_PATH") {
        let path = PathBuf::from(&env_path);
        if path.exists() {
            return Some(path);
        }
    }

    // Search in PATH using `which`
    if let Ok(output) = Command::new("which").arg("anylinuxfs").output() {
        if output.status.success() {
            let path_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !path_str.is_empty() {
                let path = PathBuf::from(&path_str);
                if path.exists() {
                    return Some(path);
                }
            }
        }
    }

    // Fall back to common locations
    for search_path in SEARCH_PATHS {
        let path = Path::new(search_path);
        if path.exists() {
            return Some(path.to_path_buf());
        }
    }

    None
}

/// Get the cached path to anylinuxfs, finding it if needed
fn get_anylinuxfs_path() -> Option<&'static PathBuf> {
    ANYLINUXFS_PATH.get_or_init(find_anylinuxfs).as_ref()
}

/// Check if the anylinuxfs CLI is available
pub fn is_available() -> bool {
    get_anylinuxfs_path().is_some()
}

/// Get the version of the anylinuxfs CLI
pub fn get_version() -> Option<String> {
    let cli_path = get_anylinuxfs_path()?;

    let output = Command::new(cli_path)
        .arg("--version")
        .output()
        .ok()?;

    if output.status.success() {
        let version_str = String::from_utf8_lossy(&output.stdout);
        // Parse "anylinuxfs 0.10.2" -> "0.10.2"
        version_str
            .trim()
            .strip_prefix("anylinuxfs ")
            .map(|v| v.to_string())
            .or_else(|| Some(version_str.trim().to_string()))
    } else {
        None
    }
}

/// Get the path to the anylinuxfs CLI
pub fn get_path() -> Option<&'static Path> {
    get_anylinuxfs_path().map(|p| p.as_path())
}

/// Run `anylinuxfs status` (no sudo) and return the raw output.
/// Returns empty string when nothing is mounted, one line per mount otherwise.
/// Format: "/dev/disk4s1 on /Volumes/ntfs-test (ntfs, uid=501, ...) VM[cpus: 1, ram: 512 MiB]"
pub fn get_status() -> Option<String> {
    let cli_path = get_anylinuxfs_path()?;
    let output = Command::new(cli_path)
        .arg("status")
        .stdin(Stdio::piped())
        .output()
        .ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        None
    }
}

/// Execute an anylinuxfs command with optional sudo elevation
///
/// When `silent` is true and sudo credentials have expired, returns an
/// `AUTH_EXPIRED` error instead of showing an interactive password dialog.
/// This is used for automatic background refreshes (e.g. disk-watcher events)
/// so the user isn't bombarded with auth dialogs while away from the computer.
pub fn execute_command(args: &[&str], needs_sudo: bool, passphrase: Option<&str>, silent: bool) -> Result<String, String> {
    if needs_sudo {
        execute_with_sudo(args, passphrase, silent)
    } else {
        execute_direct(args, passphrase)
    }
}

/// Execute an anylinuxfs command using the Rust-owned elevation policy.
pub fn execute_command_with_elevation(
    args: &[&str],
    needs_sudo: bool,
    passphrase: Option<&str>,
    silent: bool,
    elevation_mode: ElevationMode,
    elevation_state: &ElevationState,
    terminal_interaction: TerminalInteraction,
) -> Result<String, CommandExecutionError> {
    if needs_sudo {
        match elevation_mode {
            ElevationMode::Native => execute_with_sudo(args, passphrase, silent)
                .map_err(|error| {
                    if error == "ALFS_SILENT_AUTH_EXPIRED" {
                        CommandExecutionError::InteractionRequired
                    } else {
                        CommandExecutionError::Failed(error)
                    }
                }),
            ElevationMode::InteractiveTerminal => execute_in_terminal(
                elevation_state,
                get_anylinuxfs_path().ok_or_else(|| {
                    CommandExecutionError::Failed(
                        "anylinuxfs CLI not found in PATH or standard locations".to_string(),
                    )
                })?,
                args,
                silent,
                terminal_interaction,
            )
            .map_err(|error| match error {
                TerminalExecutionError::InteractionRequired => {
                    CommandExecutionError::InteractionRequired
                }
                TerminalExecutionError::Cancelled => CommandExecutionError::Cancelled,
                TerminalExecutionError::TimedOut => CommandExecutionError::TimedOut,
                TerminalExecutionError::CommandFailed { output, .. } if !output.is_empty() => {
                    CommandExecutionError::Failed(sanitize_error(&output, ""))
                }
                other => CommandExecutionError::Failed(other.to_string()),
            }),
        }
    } else {
        execute_direct(args, passphrase).map_err(CommandExecutionError::Failed)
    }
}

fn execute_direct(args: &[&str], passphrase: Option<&str>) -> Result<String, String> {
    let cli_path = get_anylinuxfs_path()
        .ok_or_else(|| "anylinuxfs CLI not found in PATH or standard locations".to_string())?;

    let mut cmd = Command::new(cli_path);
    cmd.args(args);
    // Use piped stdin instead of null - libkrun's epoll fails with /dev/null
    cmd.stdin(Stdio::piped());

    if let Some(pass) = passphrase {
        cmd.env("ALFS_PASSPHRASE", pass);
    }

    let output = cmd.output().map_err(|e| format!("Failed to execute command: {}", e))?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        Err(sanitize_error(&stdout, &stderr))
    }
}

const ASKPASS_PREFIX: &str = "anylinuxfs-askpass-";

/// True once sudo has authenticated and is running the command as its child.
/// Killing sudo after that would orphan the root command, not stop it.
fn sudo_command_started(sudo_pid: u32) -> bool {
    child_process_ids(sudo_pid)
        .into_iter()
        .filter_map(process_identity)
        .any(|identity| !identity.contains(ASKPASS_PREFIX))
}

/// Try sudo via native PAM auth (handles cached credentials, Touch ID, Apple Watch)
/// Returns None if auth fails/unavailable, falling back to askpass dialog
fn try_sudo_native(cli_path: &Path, args: &[&str], passphrase: Option<&str>) -> Option<Result<String, String>> {
    let cli_path_str = cli_path.to_string_lossy();
    let mut sudo_args: Vec<&str> = if passphrase.is_some() {
        vec!["--preserve-env=ALFS_PASSPHRASE", "--", &*cli_path_str]
    } else {
        vec!["--", &*cli_path_str]
    };
    sudo_args.extend(args.iter().copied());

    let mut cmd = Command::new("sudo");
    cmd.args(&sudo_args);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    if let Some(pass) = passphrase {
        cmd.env("ALFS_PASSPHRASE", pass);
    }

    let mut child = cmd.spawn().ok()?;

    // Native auth (cached creds, biometric) is fast — give it 10 seconds.
    // The command itself may take much longer, e.g. to download the VM image.
    let timeout = Duration::from_secs(10);
    let start = Instant::now();
    let mut command_started = false;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(ref mut out) = child.stdout {
                    let _ = out.read_to_string(&mut stdout);
                }
                if let Some(ref mut err) = child.stderr {
                    let _ = err.read_to_string(&mut stderr);
                }

                if status.success() {
                    return Some(Ok(stdout));
                }
                // If sudo failed because no credential (user denied Touch ID
                // or no cached credential), return None to fall back to askpass
                if stderr.contains("a password is required")
                    || stderr.contains("no askpass")
                    || stderr.contains("a terminal is required")
                {
                    return None;
                }
                // Real error — return it
                return Some(Err(sanitize_error(&stdout, &stderr)));
            }
            Ok(None) => {
                if !command_started && start.elapsed() > timeout {
                    command_started = sudo_command_started(child.id());
                    if !command_started {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None; // Timeout — fall back to askpass
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

fn execute_with_sudo(args: &[&str], passphrase: Option<&str>, silent: bool) -> Result<String, String> {
    let cli_path = get_anylinuxfs_path()
        .ok_or_else(|| "anylinuxfs CLI not found in PATH or standard locations".to_string())?;

    // Try native PAM auth first (handles cached credentials, Touch ID, Apple Watch)
    // If it fails or is unavailable, fall back to askpass password dialog
    match try_sudo_native(cli_path, args, passphrase) {
        Some(Ok(stdout)) => return Ok(stdout),
        Some(Err(e)) => return Err(e),
        None => {
            if silent {
                log::debug!("sudo: native auth expired, silent mode — skipping password dialog");
                return Err("ALFS_SILENT_AUTH_EXPIRED".to_string());
            }
            log::debug!("sudo: native auth unavailable, falling back to password dialog");
        }
    }

    // Fall back to askpass dialog
    let askpass_script = create_askpass_script()?;

    // Preserve ALFS_PASSPHRASE through sudo — env_reset strips it otherwise
    let cli_path_str = cli_path.to_string_lossy();
    let mut sudo_args: Vec<&str> = if passphrase.is_some() {
        vec!["-A", "--preserve-env=ALFS_PASSPHRASE", "--", &cli_path_str]
    } else {
        vec!["-A", "--", &cli_path_str]
    };
    sudo_args.extend(args.iter().copied());

    let mut cmd = Command::new("sudo");
    cmd.args(&sudo_args);
    cmd.env("SUDO_ASKPASS", &askpass_script);
    // Use piped stdin instead of null - libkrun's epoll fails with /dev/null
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    if let Some(pass) = passphrase {
        cmd.env("ALFS_PASSPHRASE", pass);
    }

    // Spawn the process so we can handle it with timeout
    let mut child = cmd.spawn()
        .map_err(|e| format!("Failed to execute sudo: {}", e))?;

    // Allow 30 seconds to enter the password; the command itself is not limited
    let timeout = Duration::from_secs(30);
    let start = Instant::now();
    let mut command_started = false;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // Process finished
                let _ = fs::remove_file(&askpass_script);

                let mut stdout = String::new();
                let mut stderr = String::new();

                if let Some(ref mut out) = child.stdout {
                    let _ = out.read_to_string(&mut stdout);
                }
                if let Some(ref mut err) = child.stderr {
                    let _ = err.read_to_string(&mut stderr);
                }

                if status.success() {
                    return Ok(stdout);
                } else {
                    // Check for wrong password or cancelled
                    if stderr.contains("incorrect password") {
                        return Err("Incorrect password".to_string());
                    } else if stderr.contains("no askpass program") || stderr.contains("no password was provided") {
                        return Err("Authentication cancelled".to_string());
                    } else {
                        return Err(sanitize_error(&stdout, &stderr));
                    }
                }
            }
            Ok(None) => {
                // Process still running
                if !command_started && start.elapsed() > timeout {
                    command_started = sudo_command_started(child.id());
                    if !command_started {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = fs::remove_file(&askpass_script);
                        return Err("Administrator authentication timed out".to_string());
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                let _ = fs::remove_file(&askpass_script);
                return Err(format!("Error waiting for process: {}", e));
            }
        }
    }
}

fn create_askpass_script() -> Result<String, String> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    // Create askpass script that uses osascript to prompt for password
    // The password goes directly from osascript to sudo, never through our app
    let script_content = r#"#!/bin/bash
osascript -e 'Tell application "System Events" to display dialog "anylinuxfs requires administrator privileges." & return & return & "Enter your password:" with hidden answer default answer "" buttons {"Cancel", "OK"} default button "OK" with title "Authentication Required" with icon caution' -e 'text returned of result' 2>/dev/null
"#;

    // Use tempfile for a cryptographically random filename, preventing symlink attacks
    let mut file = tempfile::Builder::new()
        .prefix(ASKPASS_PREFIX)
        .suffix(".sh")
        .tempfile()
        .map_err(|e| format!("Failed to create askpass script: {}", e))?;

    // Set restrictive permissions (owner-only executable)
    file.as_file().set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("Failed to set askpass script permissions: {}", e))?;

    file.write_all(script_content.as_bytes())
        .map_err(|e| format!("Failed to write askpass script: {}", e))?;

    // Persist the file (disables auto-delete) so sudo can read it;
    // the caller is responsible for removing it after use
    let (_, path) = file.keep()
        .map_err(|e| format!("Failed to persist askpass script: {}", e))?;

    Ok(path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_timeout_only_applies_before_the_command_starts() {
        let dir = tempfile::tempdir().unwrap();
        let askpass = dir.path().join(format!("{}test.sh", ASKPASS_PREFIX));
        fs::write(&askpass, "sleep 5; :").unwrap();
        for (script, started) in [
            ("exec sleep 5".to_string(), false),
            (format!("/bin/sh '{}'; :", askpass.display()), false),
            ("sleep 5; :".to_string(), true),
        ] {
            let mut sudo = Command::new("/bin/sh").args(["-c", &script]).spawn().unwrap();
            std::thread::sleep(Duration::from_millis(500));
            let children = child_process_ids(sudo.id());
            assert_eq!(sudo_command_started(sudo.id()), started, "{}", script);
            let _ = sudo.kill();
            let _ = sudo.wait();
            for child in children {
                let _ = Command::new("/bin/kill").arg(child.to_string()).status();
            }
        }
    }

    #[test]
    fn key_file_unlock_failures_have_an_actionable_error() {
        for output in ["No key available with this passphrase.", "Error: zfs load-key failed for pool tank", "Key load error: Incorrect key provided for tank", "Failed to decrypt BitLocker volume"] {
            assert_eq!(sanitize_error("", output), "Encryption unlock failed - incorrect credentials or unable to load encryption key");
        }
    }

    #[test]
    fn informational_crypto_output_does_not_hide_filesystem_errors() {
        let stdout = "Encrypted LUKS volume decrypted; passphrase accepted\n";
        for (stderr, expected) in [
            ("Error: XFS log needs recovery", "XFS log needs recovery"),
            ("Error: cannot import pool: unsupported feature", "cannot import pool: unsupported feature"),
            ("Permission denied", "Permission denied - try running with administrator privileges"),
        ] {
            let message = sanitize_error(stdout, stderr);
            assert_eq!(message, expected);
            assert!(!is_unlock_failure(&message));
        }
        assert!(!is_unlock_failure(stdout));
        assert!(!is_unlock_failure("Incorrect password for administrator elevation"));
    }

    #[test]
    fn missing_files_are_not_reported_as_unmounted_filesystems() {
        assert_eq!(sanitize_error("", "No such file or directory"), "A required file or device could not be found - check logs for details");
    }

    #[test]
    fn endpoint_privilege_denial_has_a_specific_error() {
        let message = sanitize_error(
            "Execution blocked: user does not have Admin rights",
            "",
        );
        assert_eq!(message, "Administrator elevation was blocked by system policy");
    }
}
