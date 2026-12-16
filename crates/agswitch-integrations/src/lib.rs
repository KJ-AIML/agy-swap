use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration as StdDuration, SystemTime};

use agswitch_engine::domain;
use agswitch_engine::spec::{
    AccountProfile, LaunchSpec, RunningInstance, TranscriptFeed, TranscriptStep, UpdateCheckState,
};
use agswitch_engine::{BoxFut, ClockPort, ProcessPort, TranscriptPort, WorkspaceLinkPort};
use agswitch_primitives::{AppError, RuntimeOs};
use chrono::{DateTime, Duration, Utc};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const MAX_TRANSCRIPT_BYTES: u64 = 8 * 1024 * 1024;
const GRACEFUL_CLOSE_POLLS: usize = 18;

/// Resolve platform-appropriate application data directory (overrideable via `AGSWITCH_DATA_DIR`).
pub fn default_data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("AGSWITCH_DATA_DIR")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir);
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("AgSwitch")
}

/// Resolve isolated account vaults directory (respects legacy `C:\AntigravityProfiles` on Windows).
pub fn default_profiles_root_dir(data_dir: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let legacy = PathBuf::from(r"C:\AntigravityProfiles");
        if legacy.exists() {
            return legacy;
        }
    }
    data_dir.join("Profiles")
}

/// Resolve default Antigravity executable path across macOS and Windows.
pub fn default_antigravity_bin_path() -> String {
    if let Ok(override_bin) = std::env::var("AGSWITCH_ANTIGRAVITY_BIN")
        && !override_bin.trim().is_empty()
    {
        return override_bin;
    }

    #[cfg(target_os = "macos")]
    {
        let system_app = PathBuf::from("/Applications/Antigravity.app/Contents/MacOS/Antigravity");
        if system_app.exists() {
            return system_app.to_string_lossy().into_owned();
        }
        if let Some(home) = dirs::home_dir() {
            let user_app = home.join("Applications/Antigravity.app/Contents/MacOS/Antigravity");
            if user_app.exists() {
                return user_app.to_string_lossy().into_owned();
            }
        }
        "/Applications/Antigravity.app/Contents/MacOS/Antigravity".to_owned()
    }

    #[cfg(target_os = "windows")]
    {
        let candidates = windows_antigravity_candidates();
        candidates
            .iter()
            .find(|p| p.is_file())
            .or_else(|| candidates.first())
            .map_or_else(
                || r"C:\Program Files\Antigravity\Antigravity.exe".to_owned(),
                |p| p.to_string_lossy().into_owned(),
            )
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "/usr/bin/antigravity".to_owned()
    }
}

/// Known per-user and machine-wide Antigravity install locations on Windows, in priority order.
#[cfg(target_os = "windows")]
fn windows_antigravity_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(local) = dirs::data_local_dir() {
        let programs = local.join("Programs");
        out.push(programs.join("Antigravity").join("Antigravity.exe"));
        out.push(programs.join("Antigravity IDE").join("Antigravity.exe"));
        out.push(local.join("Antigravity").join("Antigravity.exe"));
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(pf) = std::env::var(var)
            && !pf.trim().is_empty()
        {
            out.push(
                PathBuf::from(pf)
                    .join("Antigravity")
                    .join("Antigravity.exe"),
            );
        }
    }
    out
}

/// Resolve primary OS user home directory.
pub fn primary_home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// Wall-clock UTC adapter.
#[derive(Debug, Default, Clone)]
pub struct SystemClockAdapter;

impl ClockPort for SystemClockAdapter {
    fn now_utc(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Cross-platform OS process controller built with pure-Rust `sysinfo` (zero `unsafe`).
#[derive(Debug, Default)]
pub struct OsProcessAdapter;

impl OsProcessAdapter {
    pub fn new() -> Self {
        Self
    }

    fn is_antigravity_main_name(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        lower == "antigravity" || lower == "antigravity.exe"
    }

    fn is_sidecar_name(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        lower == "antigravity"
            || lower == "antigravity.exe"
            || lower.starts_with("language_server")
            || lower == "node"
            || lower == "node.exe"
            || lower == "chrome_crashpad_handler"
            || lower == "chrome_crashpad_handler.exe"
            || lower == "cmd.exe"
    }

    fn process_exists(pid: u32) -> bool {
        let Ok(mut sys) = System::new() else {
            return false;
        };
        let target = Pid::from_u32(pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[target]),
            true,
            ProcessRefreshKind::nothing(),
        );
        sys.process(target).is_some()
    }

    fn format_cmdline(cmd: &[std::ffi::OsString]) -> String {
        cmd.iter()
            .map(|part| {
                let s = part.to_string_lossy();
                if s.contains(' ') && !s.starts_with('"') && !s.contains("=\"") {
                    if let Some((flag, val)) = s.split_once('=')
                        && flag.starts_with("--")
                    {
                        format!("{flag}=\"{val}\"")
                    } else {
                        format!("\"{s}\"")
                    }
                } else {
                    s.into_owned()
                }
            })
            .collect::<Vec<String>>()
            .join(" ")
    }

    fn extract_user_data_dir_from_argv(cmd: &[std::ffi::OsString]) -> Option<String> {
        let mut iter = cmd.iter();
        while let Some(arg) = iter.next() {
            let s = arg.to_string_lossy();
            if let Some(val) = s.strip_prefix("--user-data-dir=") {
                let norm = domain::normalize_path(val);
                if !norm.is_empty() {
                    return Some(norm);
                }
            } else if s.eq_ignore_ascii_case("--user-data-dir")
                && let Some(next_arg) = iter.next()
            {
                let norm = domain::normalize_path(&next_arg.to_string_lossy());
                if !norm.is_empty() {
                    return Some(norm);
                }
            }
        }
        None
    }

    /// Resolve `/path/to/Foo.app` when `exe` points to `/path/to/Foo.app/Contents/MacOS/<bin>`.
    #[cfg(any(target_os = "macos", test))]
    fn macos_app_bundle_for_executable(exe: &Path) -> Option<PathBuf> {
        let macos_dir = exe.parent()?;
        if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
            return None;
        }
        let contents_dir = macos_dir.parent()?;
        if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
            return None;
        }
        let app_bundle = contents_dir.parent()?;
        let is_app = app_bundle
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
        is_app.then(|| app_bundle.to_path_buf())
    }

    fn send_graceful_terminate(pid: u32) {
        #[cfg(target_os = "windows")]
        {
            let _ = hidden_command("taskkill.exe")
                .args(["/PID", &pid.to_string(), "/T"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    fn send_force_kill(pid: u32) {
        #[cfg(target_os = "windows")]
        {
            let _ = hidden_command("taskkill.exe")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

impl ProcessPort for OsProcessAdapter {
    fn binary_exists(&self, path: &str) -> bool {
        !path.trim().is_empty() && Path::new(path).exists()
    }

    fn list_running_main_instances(&self) -> Result<Vec<RunningInstance>, AppError> {
        let mut sys = System::new()
            .map_err(|e| AppError::Integration(format!("sysinfo init failed: {e}")))?;
        let refresh = ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_exe(UpdateKind::Always);
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

        let mut results = Vec::new();
        for (pid, process) in sys.processes() {
            let name = process.name().to_string_lossy();
            if !Self::is_antigravity_main_name(&name) {
                continue;
            }
            let cmd = Self::format_cmdline(process.cmd());
            if cmd.trim().is_empty() || domain::is_child_process(&cmd) {
                continue;
            }
            let user_data_dir = Self::extract_user_data_dir_from_argv(process.cmd())
                .or_else(|| domain::extract_user_data_dir(&cmd));
            results.push(RunningInstance {
                pid: pid.as_u32(),
                user_data_dir,
                command_line: cmd,
            });
        }
        results.sort_by_key(|r| r.pid);
        Ok(results)
    }

    fn close_instance(&self, pid: u32) -> BoxFut<'_, Result<(), AppError>> {
        Box::pin(async move {
            Self::send_graceful_terminate(pid);
            for _ in 0..GRACEFUL_CLOSE_POLLS {
                if !Self::process_exists(pid) {
                    return Ok(());
                }
                tokio::time::sleep(StdDuration::from_millis(100)).await;
            }
            if Self::process_exists(pid) {
                Self::send_force_kill(pid);
            }
            Ok(())
        })
    }

    fn close_orphan_sidecars<'a>(
        &'a self,
        profile: &'a AccountProfile,
    ) -> BoxFut<'a, Result<(), AppError>> {
        Box::pin(async move {
            if profile.is_default_profile || profile.root_path.trim().is_empty() {
                return Ok(());
            }
            let norm_slash = domain::normalize_path(&profile.root_path);
            let norm_backslash = norm_slash.replace('/', "\\");
            let escaped = norm_slash.replace(' ', "%20");
            let self_pid = std::process::id();

            let mut sys = System::new()
                .map_err(|e| AppError::Integration(format!("sysinfo init failed: {e}")))?;
            let refresh = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always);
            sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

            let mut matching_pids = Vec::new();
            for (pid, proc_info) in sys.processes() {
                let raw_pid = pid.as_u32();
                if raw_pid == self_pid {
                    continue;
                }
                let name = proc_info.name().to_string_lossy();
                if !Self::is_sidecar_name(&name) {
                    continue;
                }
                let cmd = Self::format_cmdline(proc_info.cmd());
                let cmd_lower = cmd.to_ascii_lowercase();
                if cmd_lower.contains(&norm_slash.to_ascii_lowercase())
                    || cmd_lower.contains(&norm_backslash.to_ascii_lowercase())
                    || cmd_lower.contains(&escaped.to_ascii_lowercase())
                {
                    matching_pids.push(raw_pid);
                }
            }

            for pid in matching_pids {
                Self::send_force_kill(pid);
            }
            Ok(())
        })
    }

    fn launch_spec(&self, spec: &LaunchSpec) -> Result<(), AppError> {
        let exe = Path::new(&spec.exe_path);
        if !exe.exists() {
            return Err(AppError::Integration(format!(
                "Antigravity executable not found at '{}'",
                spec.exe_path
            )));
        }

        // On macOS, launch `.app` bundles through LaunchServices (`open -n -a`) so the OS assigns
        // TCC Responsible Process (Microphone, Camera, Screen Recording, Keychain ACLs) to
        // `Antigravity.app` itself (PPID=1) instead of inheriting `AGY Swap.app`'s bundle identity.
        #[cfg(target_os = "macos")]
        if let Some(app_bundle) = Self::macos_app_bundle_for_executable(exe)
            && app_bundle.is_dir()
        {
            let mut cmd = Command::new("/usr/bin/open");
            cmd.arg("-n")
                .arg("-a")
                .arg(&app_bundle)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());

            // Strip removed vars and any inherited `ANTIGRAVITY_*` session vars from `open`'s
            // environment so launching AGY Swap / `agswitch` from inside an Antigravity terminal
            // or agent shell never leaks parent session identity into the newly spawned instance.
            for (k, _) in std::env::vars() {
                if k.starts_with("ANTIGRAVITY_") {
                    cmd.env_remove(&k);
                }
            }
            for key in &spec.env_removals {
                cmd.env_remove(key);
            }
            for (k, v) in &spec.env_overrides {
                cmd.arg("--env").arg(format!("{k}={v}"));
            }
            if !spec.arguments.is_empty() {
                cmd.arg("--args").args(&spec.arguments);
            }

            let output = cmd.output().map_err(|e| {
                AppError::Integration(format!("failed to invoke macOS LaunchServices open: {e}"))
            })?;
            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                return Err(AppError::Integration(format!(
                    "macOS LaunchServices failed to launch '{}': {}",
                    app_bundle.display(),
                    err.trim()
                )));
            }
            return Ok(());
        }

        let mut cmd = Command::new(exe);
        cmd.args(&spec.arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        if let Some(parent) = exe.parent() {
            cmd.current_dir(parent);
        }
        for (k, _) in std::env::vars() {
            if k.starts_with("ANTIGRAVITY_") {
                cmd.env_remove(&k);
            }
        }
        for key in &spec.env_removals {
            cmd.env_remove(key);
        }
        for (k, v) in &spec.env_overrides {
            cmd.env(k, v);
        }

        #[cfg(target_os = "windows")]
        {
            // Fully detach Antigravity from AGY Swap / the CLI console: no inherited console,
            // and its own process group so Ctrl+C in a terminal never propagates to it.
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }

        cmd.spawn()
            .map_err(|e| AppError::Integration(format!("failed to launch Antigravity: {e}")))?;
        Ok(())
    }

    fn focus_instance(&self, pid: u32) -> Result<bool, AppError> {
        #[cfg(target_os = "macos")]
        {
            let script = format!(
                "tell application \"System Events\" to set frontmost of first process whose unix id is {pid} to true"
            );
            let status = Command::new("osascript")
                .args(["-e", &script])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| AppError::Integration(format!("osascript focus failed: {e}")))?;
            Ok(status.success())
        }

        #[cfg(target_os = "windows")]
        {
            // `AppActivate` returns a bool; surface it via the exit code (PowerShell exits 0 otherwise).
            let script = format!(
                "if ((New-Object -ComObject WScript.Shell).AppActivate({pid})) {{ exit 0 }} else {{ exit 1 }}"
            );
            let status = hidden_command("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| AppError::Integration(format!("powershell focus failed: {e}")))?;
            Ok(status.success())
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = pid;
            Ok(false)
        }
    }
}

/// Header written at line 1 of every AGY Swap managed shell shim so we never overwrite
/// user-authored dotfiles.
#[cfg(unix)]
const SHELL_BRIDGE_HEADER: &str = "# Managed by AGY Swap — shell HOME bridge";

#[cfg(unix)]
fn posix_single_quote(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\\''");
    format!("'{escaped}'")
}

/// Cross-platform workspace symlink/junction and safe vault lifecycle adapter.
#[derive(Debug, Clone)]
pub struct OsWorkspaceLinkAdapter {
    primary_home: PathBuf,
    runtime_os: RuntimeOs,
}

impl OsWorkspaceLinkAdapter {
    pub fn new(primary_home: PathBuf) -> Self {
        Self {
            primary_home,
            runtime_os: RuntimeOs::current(),
        }
    }

    fn is_link_or_reparse_point(path: &Path) -> bool {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return true;
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    fn create_dir_link(link_path: &Path, target_path: &Path) -> Result<(), AppError> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target_path, link_path).map_err(|e| {
                AppError::Integration(format!(
                    "failed to create symlink '{}' -> '{}': {e}",
                    link_path.display(),
                    target_path.display()
                ))
            })
        }

        #[cfg(target_os = "windows")]
        {
            let args = format!(
                "/c mklink /J \"{}\" \"{}\"",
                link_path.display(),
                target_path.display()
            );
            let output = hidden_command("cmd.exe")
                .args(["/c", "mklink", "/J"])
                .arg(link_path)
                .arg(target_path)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .map_err(|e| {
                    AppError::Integration(format!("failed to invoke mklink ({args}): {e}"))
                })?;
            if !output.status.success() || !Self::is_link_or_reparse_point(link_path) {
                let err = String::from_utf8_lossy(&output.stderr);
                return Err(AppError::Integration(format!(
                    "mklink /J failed for '{}': {err}",
                    link_path.display()
                )));
            }
            Ok(())
        }
    }

    fn remove_link_only(link_path: &Path) -> Result<(), AppError> {
        #[cfg(unix)]
        {
            fs::remove_file(link_path).map_err(|e| {
                AppError::Integration(format!("failed to unlink '{}': {e}", link_path.display()))
            })
        }

        #[cfg(target_os = "windows")]
        {
            // `fs::remove_dir` (`RemoveDirectoryW`) on an NTFS junction / directory symlink deletes
            // ONLY the reparse point and never recurses into the target. File symlinks need
            // `remove_file` instead.
            fs::remove_dir(link_path)
                .or_else(|_| fs::remove_file(link_path))
                .map_err(|e| {
                    AppError::Integration(format!(
                        "failed to remove junction '{}': {e}",
                        link_path.display()
                    ))
                })
        }
    }

    fn unlink_all_links_under(root: &Path) -> Result<(), AppError> {
        if !root.exists() && !Self::is_link_or_reparse_point(root) {
            return Ok(());
        }
        if Self::is_link_or_reparse_point(root) {
            return Self::remove_link_only(root);
        }
        let Ok(entries) = fs::read_dir(root) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if Self::is_link_or_reparse_point(&path) {
                Self::remove_link_only(&path)?;
            } else if path.is_dir() {
                Self::unlink_all_links_under(&path)?;
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    fn write_managed_shell_shim(path: &Path, content: &str) -> Result<(), AppError> {
        // Rule R1: NEVER write through a symlink into the user's primary home.
        if Self::is_link_or_reparse_point(path) {
            return Ok(());
        }
        if path.exists() {
            if !path.is_file() {
                return Ok(());
            }
            if let Ok(existing) = fs::read_to_string(path) {
                if !existing.starts_with(SHELL_BRIDGE_HEADER) {
                    // Preserve user-authored dotfile untouched.
                    return Ok(());
                }
                if existing == content {
                    return Ok(());
                }
            } else {
                return Ok(());
            }
        }
        fs::write(path, content).map_err(|e| {
            AppError::Integration(format!(
                "failed to write shell HOME bridge '{}': {e}",
                path.display()
            ))
        })
    }

    #[cfg(unix)]
    fn ensure_unix_shell_home_bridge(&self, profile_root: &Path) -> Result<(), AppError> {
        if profile_root == self.primary_home {
            return Ok(());
        }
        fs::create_dir_all(profile_root).map_err(|e| {
            AppError::Integration(format!(
                "failed to ensure profile root '{}' for shell bridge: {e}",
                profile_root.display()
            ))
        })?;

        let home_str = self.primary_home.to_string_lossy();
        let xdg_config = self.primary_home.join(".config");
        let xdg_data = self.primary_home.join(".local").join("share");
        let real_zshenv = self.primary_home.join(".zshenv");
        let real_bash_profile = self.primary_home.join(".bash_profile");
        let real_bashrc = self.primary_home.join(".bashrc");

        let q_home = posix_single_quote(&home_str);
        let q_xdg_config = posix_single_quote(&xdg_config.to_string_lossy());
        let q_xdg_data = posix_single_quote(&xdg_data.to_string_lossy());
        let q_zshenv = posix_single_quote(&real_zshenv.to_string_lossy());
        let q_bash_profile = posix_single_quote(&real_bash_profile.to_string_lossy());
        let q_bashrc = posix_single_quote(&real_bashrc.to_string_lossy());

        let zshenv_content = format!(
            "{SHELL_BRIDGE_HEADER}\n\
             # Restores the primary OS HOME for real interactive PTY terminals (no -c) and\n\
             # non-interactive Antigravity agent command shells so CLI tools (gh, git, ssh,\n\
             # macOS Keychain, cargo, npm) work across every profile while Antigravity itself\n\
             # — including Electron's `zsh -ilc` startup env probe — stays strictly isolated.\n\
             if [[ ( -o interactive && -t 0 && -t 1 && -z \"${{ZSH_EXECUTION_STRING:-}}\" ) || ( -n \"${{ANTIGRAVITY_AGENT:-}}\" && ! -o interactive ) ]]; then\n\
               if [[ -z \"${{AGSWITCH_PROFILE_HOME:-}}\" ]]; then\n\
                 export AGSWITCH_PROFILE_HOME=\"$HOME\"\n\
               fi\n\
               export HOME={q_home}\n\
               export XDG_CONFIG_HOME={q_xdg_config}\n\
               export XDG_DATA_HOME={q_xdg_data}\n\
               unset ZDOTDIR\n\
               if [[ -f {q_zshenv} ]]; then\n\
                 source {q_zshenv}\n\
               fi\n\
             fi\n"
        );

        let bash_profile_content = format!(
            "{SHELL_BRIDGE_HEADER}\n\
             case \"$-\" in\n\
               *i*) [ -t 0 ] && [ -t 1 ] && [ -z \"${{BASH_EXECUTION_STRING:-}}\" ] && _agswitch_restore=1 || _agswitch_restore=0 ;;\n\
               *) [ -n \"${{ANTIGRAVITY_AGENT:-}}\" ] && _agswitch_restore=1 || _agswitch_restore=0 ;;\n\
             esac\n\
             if [ \"$_agswitch_restore\" = \"1\" ]; then\n\
               [ -z \"${{AGSWITCH_PROFILE_HOME:-}}\" ] && export AGSWITCH_PROFILE_HOME=\"$HOME\"\n\
               export HOME={q_home}\n\
               export XDG_CONFIG_HOME={q_xdg_config}\n\
               export XDG_DATA_HOME={q_xdg_data}\n\
               [ -f {q_bash_profile} ] && . {q_bash_profile}\n\
             fi\n\
             unset _agswitch_restore\n"
        );

        let bashrc_content = format!(
            "{SHELL_BRIDGE_HEADER}\n\
             case \"$-\" in\n\
               *i*) [ -t 0 ] && [ -t 1 ] && [ -z \"${{BASH_EXECUTION_STRING:-}}\" ] && _agswitch_restore=1 || _agswitch_restore=0 ;;\n\
               *) [ -n \"${{ANTIGRAVITY_AGENT:-}}\" ] && _agswitch_restore=1 || _agswitch_restore=0 ;;\n\
             esac\n\
             if [ \"$_agswitch_restore\" = \"1\" ]; then\n\
               [ -z \"${{AGSWITCH_PROFILE_HOME:-}}\" ] && export AGSWITCH_PROFILE_HOME=\"$HOME\"\n\
               export HOME={q_home}\n\
               export XDG_CONFIG_HOME={q_xdg_config}\n\
               export XDG_DATA_HOME={q_xdg_data}\n\
               [ -f {q_bashrc} ] && . {q_bashrc}\n\
             fi\n\
             unset _agswitch_restore\n"
        );

        Self::write_managed_shell_shim(&profile_root.join(".zshenv"), &zshenv_content)?;
        Self::write_managed_shell_shim(&profile_root.join(".bash_profile"), &bash_profile_content)?;
        Self::write_managed_shell_shim(&profile_root.join(".bashrc"), &bashrc_content)?;
        Ok(())
    }

    fn rescue_standalone_conversations(src_ag: &Path, dst_ag: &Path) {
        let src_conv = src_ag.join("conversations");
        let dst_conv = dst_ag.join("conversations");
        if src_conv.is_dir()
            && fs::create_dir_all(&dst_conv).is_ok()
            && let Ok(entries) = fs::read_dir(&src_conv)
        {
            for entry in entries.flatten() {
                let src_file = entry.path();
                if src_file.is_file() {
                    let dst_file = dst_conv.join(entry.file_name());
                    if !dst_file.exists() {
                        let _ = fs::copy(&src_file, &dst_file);
                    }
                }
            }
        }

        let src_brain = src_ag.join("brain");
        let dst_brain = dst_ag.join("brain");
        if src_brain.is_dir()
            && fs::create_dir_all(&dst_brain).is_ok()
            && let Ok(entries) = fs::read_dir(&src_brain)
        {
            for entry in entries.flatten() {
                let src_dir = entry.path();
                if src_dir.is_dir() {
                    let dst_dir = dst_brain.join(entry.file_name());
                    if !dst_dir.exists() {
                        copy_dir_recursive_no_overwrite(&src_dir, &dst_dir);
                    }
                }
            }
        }
    }
}

impl WorkspaceLinkPort for OsWorkspaceLinkAdapter {
    fn discover_vault_folders(&self, profiles_root: &str) -> Result<Vec<String>, AppError> {
        let root = Path::new(profiles_root);
        if !root.exists() {
            return Ok(Vec::new());
        }
        let mut dirs_found = Vec::new();
        let entries = fs::read_dir(root)
            .map_err(|e| AppError::Integration(format!("read profiles root failed: {e}")))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs_found.push(path.to_string_lossy().into_owned());
            }
        }
        dirs_found.sort();
        Ok(dirs_found)
    }

    fn ensure_dirs(&self, dirs: &[String]) -> Result<(), AppError> {
        for dir in dirs {
            fs::create_dir_all(dir)
                .map_err(|e| AppError::Integration(format!("create dir '{dir}' failed: {e}")))?;
        }
        Ok(())
    }

    fn ensure_os_runtime_links(&self, profile: &AccountProfile) -> Result<(), AppError> {
        if profile.is_default_profile || profile.root_path.trim().is_empty() {
            return Ok(());
        }

        // On macOS, isolated profiles MUST NOT symlink `<profile>/Library/Keychains` to
        // `~/Library/Keychains`: Antigravity's language_server stores OAuth credentials in the
        // default macOS `login.keychain-db` whenever it is reachable, causing secondary profiles
        // to share/overwrite the primary account's login instead of storing separate tokens in
        // `<profile>/.gemini/jetski-standalone-oauth-token`.
        //
        // Safely unlink ONLY a legacy v0.1.2 symlink pointing to the primary Keychains folder
        // (Rule R1: never remove real directories or anything inside `~/Library/Keychains`).
        #[cfg(target_os = "macos")]
        {
            let primary_keychains = self.primary_home.join("Library").join("Keychains");
            let link_path = Path::new(&profile.root_path)
                .join("Library")
                .join("Keychains");
            if Self::is_link_or_reparse_point(&link_path)
                && fs::read_link(&link_path).ok().as_deref() == Some(primary_keychains.as_path())
            {
                Self::remove_link_only(&link_path)?;
            }
        }

        // On Unix (macOS/Linux), install a managed shell HOME bridge (.zshenv / .bash_profile /
        // .bashrc) inside the isolated profile root so interactive terminals and Antigravity
        // agent shells restore the user's primary HOME (fixing macOS Keychain Not Found errors,
        // gh/git/ssh auth, and duplicated .cargo/.npm caches) while Antigravity itself stays
        // isolated under `<profile>`.
        #[cfg(unix)]
        {
            self.ensure_unix_shell_home_bridge(Path::new(&profile.root_path))?;
        }

        Ok(())
    }

    fn is_authenticated(&self, profile: &AccountProfile) -> bool {
        // Rule R2: existence check ONLY — never open or read OAuth token bytes.
        let home_str = self.primary_home.to_string_lossy();
        let marker = domain::oauth_marker_path(profile, &home_str, self.runtime_os);
        if Path::new(&marker).exists() {
            return true;
        }
        if !profile.is_default_profile && !profile.root_path.trim().is_empty() {
            let gemini_dir = Path::new(&profile.root_path).join(".gemini");
            // Support Antigravity unified standalone tokens and agy CLI file-backed tokens.
            if gemini_dir.join("jetski-standalone-oauth-token-unified").exists()
                || gemini_dir
                    .join("antigravity-cli")
                    .join("antigravity-oauth-token-unified")
                    .exists()
            {
                return true;
            }
        }
        if profile.is_default_profile {
            let install_marker = domain::primary_install_marker_path(&home_str, self.runtime_os);
            return Path::new(&install_marker).exists();
        }
        false
    }

    fn is_shared_mode_enabled(&self, profile: &AccountProfile) -> bool {
        if profile.is_default_profile {
            return true;
        }
        if profile.root_path.trim().is_empty() {
            return false;
        }
        let ag_dir = Path::new(&profile.root_path)
            .join(".gemini")
            .join("antigravity");
        Self::is_link_or_reparse_point(&ag_dir)
    }

    fn enable_shared_mode(&self, profile: &AccountProfile) -> Result<(), AppError> {
        if profile.is_default_profile || profile.root_path.trim().is_empty() {
            return Ok(());
        }
        let profile_gemini = Path::new(&profile.root_path).join(".gemini");
        let primary_gemini = self.primary_home.join(".gemini");
        fs::create_dir_all(&profile_gemini)
            .map_err(|e| AppError::Integration(format!("create profile .gemini failed: {e}")))?;
        fs::create_dir_all(&primary_gemini)
            .map_err(|e| AppError::Integration(format!("create primary .gemini failed: {e}")))?;

        let stamp = Utc::now().format("%Y%m%d%H%M%S").to_string();
        for folder in domain::SHARED_GEMINI_FOLDERS {
            let target_dir = primary_gemini.join(folder);
            let link_dir = profile_gemini.join(folder);
            fs::create_dir_all(&target_dir).map_err(|e| {
                AppError::Integration(format!("create target '{folder}' failed: {e}"))
            })?;

            if Self::is_link_or_reparse_point(&link_dir) {
                Self::remove_link_only(&link_dir)?;
            } else if link_dir.exists() {
                if folder == "antigravity" {
                    Self::rescue_standalone_conversations(&link_dir, &target_dir);
                }
                let backup = profile_gemini.join(format!("_isolated_backup_{folder}_{stamp}"));
                fs::rename(&link_dir, &backup).map_err(|e| {
                    AppError::Integration(format!("backup standalone '{folder}' failed: {e}"))
                })?;
            }

            Self::create_dir_link(&link_dir, &target_dir)?;
        }
        Ok(())
    }

    fn disable_shared_mode(&self, profile: &AccountProfile) -> Result<(), AppError> {
        if profile.is_default_profile || profile.root_path.trim().is_empty() {
            return Ok(());
        }
        let profile_gemini = Path::new(&profile.root_path).join(".gemini");
        if !profile_gemini.exists() {
            return Ok(());
        }
        for folder in domain::SHARED_GEMINI_FOLDERS {
            let link_dir = profile_gemini.join(folder);
            if Self::is_link_or_reparse_point(&link_dir) {
                Self::remove_link_only(&link_dir)?;
                fs::create_dir_all(&link_dir).map_err(|e| {
                    AppError::Integration(format!("recreate standalone '{folder}' failed: {e}"))
                })?;
            }
        }
        Ok(())
    }

    fn reset_profile_login(&self, profile: &AccountProfile) -> Result<(), AppError> {
        domain::policy::check_can_reset_login(profile)?;
        let home_str = self.primary_home.to_string_lossy();
        let marker = domain::oauth_marker_path(profile, &home_str, self.runtime_os);
        let marker_path = Path::new(&marker);
        if marker_path.exists() {
            fs::remove_file(marker_path)
                .map_err(|e| AppError::Integration(format!("remove OAuth marker failed: {e}")))?;
        }
        if !profile.root_path.trim().is_empty() {
            let gemini_dir = Path::new(&profile.root_path).join(".gemini");
            for extra in [
                gemini_dir.join("jetski-standalone-oauth-token-unified"),
                gemini_dir
                    .join("antigravity-cli")
                    .join("antigravity-oauth-token-unified"),
            ] {
                if extra.exists() {
                    let _ = fs::remove_file(extra);
                }
            }
        }
        if let Some(ud) = domain::user_data_dir(profile, self.runtime_os) {
            let ud_path = Path::new(&ud);
            if ud_path.exists() {
                Self::unlink_all_links_under(ud_path)?;
                fs::remove_dir_all(ud_path).map_err(|e| {
                    AppError::Integration(format!("clear UserData directory failed: {e}"))
                })?;
            }
            fs::create_dir_all(ud_path).map_err(|e| {
                AppError::Integration(format!("recreate UserData directory failed: {e}"))
            })?;
        }
        Ok(())
    }

    fn delete_vault_directory_safely(&self, root_path: &str) -> Result<(), AppError> {
        let path = Path::new(root_path);
        if !path.exists() {
            return Ok(());
        }
        // Rule R1: ALWAYS unlink all symlinks/junctions before recursive deletion
        Self::unlink_all_links_under(path)?;
        fs::remove_dir_all(path)
            .map_err(|e| AppError::Integration(format!("delete vault dir failed: {e}")))?;
        Ok(())
    }
}

fn copy_dir_recursive_no_overwrite(src: &Path, dst: &Path) {
    if fs::create_dir_all(dst).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    for entry in entries.flatten() {
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if sp.is_dir() {
            copy_dir_recursive_no_overwrite(&sp, &dp);
        } else if !dp.exists() {
            let _ = fs::copy(&sp, &dp);
        }
    }
}

/// Cached, byte-capped local `transcript.jsonl` reader.
#[derive(Debug)]
pub struct OsTranscriptAdapter {
    primary_home: PathBuf,
    cache: Mutex<HashMap<PathBuf, CachedTranscript>>,
}

#[derive(Debug, Clone)]
struct CachedTranscript {
    mtime: SystemTime,
    len: u64,
    steps: Vec<TranscriptStep>,
}

impl OsTranscriptAdapter {
    pub fn new(primary_home: PathBuf) -> Self {
        Self {
            primary_home,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn read_cached(&self, path: &Path, mtime: SystemTime, len: u64) -> Vec<TranscriptStep> {
        if let Ok(cache) = self.cache.lock()
            && let Some(hit) = cache.get(path)
            && hit.mtime == mtime
            && hit.len == len
        {
            return hit.steps.clone();
        }

        let fallback_ts: DateTime<Utc> = mtime.into();
        let mut steps = Vec::new();
        if let Ok(file) = fs::File::open(path) {
            let reader = BufReader::new(file.take(MAX_TRANSCRIPT_BYTES));
            for line in reader.lines().map_while(Result::ok) {
                if let Some(step) = domain::parse_transcript_line(&line, fallback_ts) {
                    steps.push(step);
                }
            }
        }

        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(
                path.to_path_buf(),
                CachedTranscript {
                    mtime,
                    len,
                    steps: steps.clone(),
                },
            );
        }
        steps
    }
}

impl TranscriptPort for OsTranscriptAdapter {
    fn load_recent_feeds(
        &self,
        profiles: &[AccountProfile],
        now: DateTime<Utc>,
    ) -> Result<Vec<TranscriptFeed>, AppError> {
        let cutoff = now - Duration::days(8);
        let mut brain_dirs: Vec<(PathBuf, Option<String>)> = Vec::new();

        let primary_brain = self
            .primary_home
            .join(".gemini")
            .join("antigravity")
            .join("brain");
        if primary_brain.is_dir() {
            brain_dirs.push((primary_brain, None));
        }

        for profile in profiles
            .iter()
            .filter(|p| !p.is_default_profile && !p.root_path.trim().is_empty())
        {
            let ag_dir = Path::new(&profile.root_path)
                .join(".gemini")
                .join("antigravity");
            if ag_dir.is_dir() && !OsWorkspaceLinkAdapter::is_link_or_reparse_point(&ag_dir) {
                let iso_brain = ag_dir.join("brain");
                if iso_brain.is_dir() {
                    brain_dirs.push((iso_brain, Some(profile.id.as_str().to_owned())));
                }
            }
        }

        let mut feeds = Vec::new();
        for (brain_dir, fixed_owner) in brain_dirs {
            let Ok(conv_dirs) = fs::read_dir(&brain_dir) else {
                continue;
            };
            for conv in conv_dirs.flatten() {
                let tf = conv
                    .path()
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                let Ok(meta) = fs::metadata(&tf) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let Ok(mtime) = meta.modified() else {
                    continue;
                };
                let last_write_utc: DateTime<Utc> = mtime.into();
                if last_write_utc < cutoff {
                    continue;
                }
                let steps = self.read_cached(&tf, mtime, meta.len());
                feeds.push(TranscriptFeed {
                    fixed_owner_profile_id: fixed_owner.clone(),
                    last_write_utc,
                    steps,
                });
            }
        }
        Ok(feeds)
    }
}

#[cfg(target_os = "windows")]
fn hidden_command(program: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
    cmd
}

/// Public GitHub Releases endpoints tracked by AGY Swap for non-blocking update notices.
pub const GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/KJ-AIML/agy-swap/releases?per_page=10";
pub const GITHUB_RELEASES_PAGE_URL: &str = "https://github.com/KJ-AIML/agy-swap/releases";

/// Query GitHub Releases for a newer platform-compatible AGY Swap build.
/// Anonymous, read-only, 5-second timeout, zero extra crates (uses OS built-in `curl`).
pub fn check_latest_github_release(current_version: &str) -> UpdateCheckState {
    let ua = format!("agy-swap/{current_version}");
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("/usr/bin/curl");
    #[cfg(target_os = "windows")]
    let mut cmd = hidden_command("curl.exe");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = Command::new("curl");

    let output = cmd
        .args([
            "-fsSL",
            "--connect-timeout",
            "4",
            "--max-time",
            "6",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: {ua}"),
            GITHUB_RELEASES_API_URL,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();

    let Ok(out) = output else {
        return UpdateCheckState::Unavailable;
    };
    if !out.status.success() {
        return UpdateCheckState::Unavailable;
    }
    let body = String::from_utf8_lossy(&out.stdout);
    domain::parse_github_releases_json(&body, current_version, RuntimeOs::current())
        .unwrap_or(UpdateCheckState::Unavailable)
}

/// Discover the official `agy` CLI executable path across standard OS locations and `PATH`.
/// Supports explicit override via `AGSWITCH_AGY_CLI_BIN` (used in tests and custom installs).
pub fn discover_agy_cli_binary(primary_home: &Path) -> Option<String> {
    if let Ok(override_path) = std::env::var("AGSWITCH_AGY_CLI_BIN")
        && !override_path.trim().is_empty()
    {
        return Some(override_path);
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "windows")]
    {
        candidates.push(primary_home.join(".local").join("bin").join("agy.exe"));
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            candidates.push(
                PathBuf::from(local_app_data)
                    .join("Programs")
                    .join("Antigravity")
                    .join("agy.exe"),
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        candidates.push(primary_home.join(".local").join("bin").join("agy"));
        candidates.push(PathBuf::from("/opt/homebrew/bin/agy"));
        candidates.push(PathBuf::from("/usr/local/bin/agy"));
    }

    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }

    // Fallback: scan PATH for `agy` / `agy.exe`
    let bin_name = if cfg!(target_os = "windows") {
        "agy.exe"
    } else {
        "agy"
    };
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let full = dir.join(bin_name);
            if full.is_file() {
                return Some(full.to_string_lossy().into_owned());
            }
        }
    }

    None
}

/// Execute the official `agy` CLI with inherited TTY/stdio under an isolated `LaunchSpec`.
/// Strips any inherited `ANTIGRAVITY_*` session variables and returns the child exit code.
pub fn exec_cli_launch_spec(spec: &LaunchSpec) -> Result<i32, AppError> {
    let exe = Path::new(&spec.exe_path);
    if !exe.exists() {
        return Err(AppError::Integration(format!(
            "Antigravity CLI ('agy') not found at '{}'. Install the official CLI first (see https://antigravity.google/docs/install?tab=cli).",
            spec.exe_path
        )));
    }

    let mut cmd = Command::new(exe);
    cmd.args(&spec.arguments)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    for (k, _) in std::env::vars() {
        if k.starts_with("ANTIGRAVITY_") {
            cmd.env_remove(&k);
        }
    }
    for key in &spec.env_removals {
        cmd.env_remove(key);
    }
    for (k, v) in &spec.env_overrides {
        cmd.env(k, v);
    }

    let status = cmd
        .status()
        .map_err(|e| AppError::Integration(format!("failed to run agy CLI '{}': {e}", spec.exe_path)))?;
    Ok(status.code().unwrap_or(1))
}

/// Open an `https://` URL in the user's default browser.
pub fn open_url_in_browser(url: &str) -> Result<(), AppError> {
    if !url.starts_with("https://") {
        return Err(AppError::Validation(
            "only https:// URLs can be opened in browser".to_owned(),
        ));
    }
    #[cfg(target_os = "macos")]
    let res = Command::new("/usr/bin/open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let res = hidden_command("cmd.exe")
        .args(["/c", "start", "", url])
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let res = Command::new("xdg-open").arg(url).spawn();

    res.map_err(|e| AppError::Integration(format!("open browser URL failed: {e}")))?;
    Ok(())
}

/// Convenience helper for app shells to open the local profiles directory in Finder / Explorer.
pub fn open_directory_in_file_manager(dir: &Path) -> Result<(), AppError> {
    fs::create_dir_all(dir)
        .map_err(|e| AppError::Integration(format!("create folder failed: {e}")))?;
    #[cfg(target_os = "macos")]
    let res = Command::new("open").arg(dir).spawn();
    // Explorer silently falls back to "Documents" when handed forward slashes.
    #[cfg(target_os = "windows")]
    let res = Command::new("explorer.exe")
        .arg(dir.to_string_lossy().replace('/', "\\"))
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let res = Command::new("xdg-open").arg(dir).spawn();

    res.map_err(|e| AppError::Integration(format!("open file manager failed: {e}")))?;
    Ok(())
}

/// Safe in-memory / temp-folder sandbox adapters so users and automated tests can exercise
/// Switch, Alongside, Stop, Add, Cooldown, Shared Chats, and Rules R1–R5 without ever touching
/// the real Antigravity application or `~/.gemini`.
pub mod sandbox {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use agswitch_engine::domain;
    use agswitch_engine::spec::{
        AccountProfile, LaunchSpec, RunningInstance, SwitcherConfig, TranscriptFeed,
        TranscriptStep, UsageLedger,
    };
    use agswitch_engine::{BoxFut, ProcessPort, TranscriptPort};
    use agswitch_primitives::{AccountId, AccountTier, AppError, RuntimeOs};
    use chrono::{DateTime, Duration, Utc};

    /// Default isolated sandbox directory under the OS temp folder (overrideable via `AGSWITCH_SANDBOX_DIR`).
    pub fn default_sandbox_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("AGSWITCH_SANDBOX_DIR")
            && !dir.trim().is_empty()
        {
            return PathBuf::from(dir);
        }
        std::env::temp_dir().join("agyswap-sandbox")
    }

    /// Resolved sandbox paths (completely isolated from `~/.gemini` and `~/Library/Application Support/AgSwitch`).
    #[derive(Debug, Clone)]
    pub struct SandboxPaths {
        pub data_dir: PathBuf,
        pub profiles_root: PathBuf,
        pub fake_home: PathBuf,
        pub running_state_file: PathBuf,
    }

    /// Seed an isolated sandbox environment with 3 demo accounts (`SC`, `Trade`, `Work Claude`)
    /// if it has not been initialized yet. Never touches real user data or OAuth tokens.
    pub fn ensure_seeded(base_dir: &Path) -> Result<SandboxPaths, AppError> {
        let data_dir = base_dir.join("data");
        let profiles_root = data_dir.join("Profiles");
        let fake_home = base_dir.join("fake_home");
        let running_state_file = base_dir.join("sandbox-running.json");

        fs::create_dir_all(&data_dir)
            .map_err(|e| AppError::Integration(format!("sandbox mkdir failed: {e}")))?;
        fs::create_dir_all(&profiles_root)
            .map_err(|e| AppError::Integration(format!("sandbox profiles mkdir failed: {e}")))?;
        fs::create_dir_all(fake_home.join(".gemini").join("antigravity").join("brain"))
            .map_err(|e| AppError::Integration(format!("sandbox fake_home mkdir failed: {e}")))?;

        let cfg_file = data_dir.join("switcher-config.json");
        if !cfg_file.exists() {
            let trade_root = profiles_root.join("Trade");
            let work_root = profiles_root.join("WorkClaude");

            let mut primary = AccountProfile::create_default();
            primary.display_name = "SC".to_owned();
            primary.subtitle = "sc.demo@gmail.com".to_owned();

            let trade = AccountProfile::create_isolated(
                AccountId::new("trade")?,
                "Trade".to_owned(),
                "trade.demo@gmail.com".to_owned(),
                "#6FD8EE".to_owned(),
                trade_root.to_string_lossy().into_owned(),
            );
            let work = AccountProfile::create_isolated(
                AccountId::new("work-claude")?,
                "Work Claude".to_owned(),
                "work.claude@gmail.com".to_owned(),
                "#FBBF24".to_owned(),
                work_root.to_string_lossy().into_owned(),
            );

            // Create empty dummy auth markers via domain::oauth_marker_path (Rule R2: zero secret material)
            let fake_home_str = fake_home.to_string_lossy();
            let runtime_os = RuntimeOs::current();
            for p in [&primary, &trade, &work] {
                let marker =
                    PathBuf::from(domain::oauth_marker_path(p, &fake_home_str, runtime_os));
                if let Some(parent) = marker.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(&marker, "");
            }

            let cfg = SwitcherConfig {
                profiles_root_dir: profiles_root.to_string_lossy().into_owned(),
                antigravity_bin_path: "/sandbox/Antigravity".to_owned(),
                last_active_profile_id: Some("default".to_owned()),
                active_cli_profile_id: Some("default".to_owned()),
                hide_default_profile: false,
                ignored_profile_paths: Vec::new(),
                profiles: vec![primary, trade, work],
            };
            let cfg_json = serde_json::to_string_pretty(&cfg)
                .map_err(|e| AppError::Store(format!("serialize sandbox config: {e}")))?;
            fs::write(&cfg_file, cfg_json)
                .map_err(|e| AppError::Store(format!("write sandbox config: {e}")))?;

            let mut tiers = BTreeMap::new();
            tiers.insert("default".to_owned(), AccountTier::Ultra);
            tiers.insert("trade".to_owned(), AccountTier::Pro);
            tiers.insert("work-claude".to_owned(), AccountTier::Pro);
            let ledger = UsageLedger {
                intervals: Vec::new(),
                cooldown_until_utc: BTreeMap::new(),
                tier_overrides: tiers,
            };
            let ledger_json = serde_json::to_string_pretty(&ledger)
                .map_err(|e| AppError::Store(format!("serialize sandbox ledger: {e}")))?;
            fs::write(data_dir.join("usage-ledger.json"), ledger_json)
                .map_err(|e| AppError::Store(format!("write sandbox ledger: {e}")))?;
        }

        if !running_state_file.exists() {
            let initial = vec![RunningInstance {
                pid: 90_001,
                user_data_dir: None,
                command_line: "/sandbox/Antigravity".to_owned(),
            }];
            let json = serde_json::to_string_pretty(&initial)
                .map_err(|e| AppError::Store(format!("serialize sandbox running: {e}")))?;
            fs::write(&running_state_file, json)
                .map_err(|e| AppError::Store(format!("write sandbox running: {e}")))?;
        }

        Ok(SandboxPaths {
            data_dir,
            profiles_root,
            fake_home,
            running_state_file,
        })
    }

    /// Simulated process adapter backed by a JSON file inside the sandbox directory.
    /// Zero OS kills and zero real Antigravity launches.
    #[derive(Debug)]
    pub struct SandboxProcessAdapter {
        state_file: PathBuf,
        lock: Mutex<()>,
    }

    impl SandboxProcessAdapter {
        pub fn new(state_file: PathBuf) -> Self {
            Self {
                state_file,
                lock: Mutex::new(()),
            }
        }

        fn read_instances(&self) -> Vec<RunningInstance> {
            fs::read_to_string(&self.state_file)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        }

        fn write_instances(&self, instances: &[RunningInstance]) -> Result<(), AppError> {
            let json = serde_json::to_string_pretty(instances)
                .map_err(|e| AppError::Integration(format!("sandbox serialize: {e}")))?;
            fs::write(&self.state_file, json)
                .map_err(|e| AppError::Integration(format!("sandbox write: {e}")))
        }
    }

    impl ProcessPort for SandboxProcessAdapter {
        fn binary_exists(&self, _path: &str) -> bool {
            true
        }

        fn list_running_main_instances(&self) -> Result<Vec<RunningInstance>, AppError> {
            let _guard = self.lock.lock();
            Ok(self.read_instances())
        }

        fn close_instance(&self, pid: u32) -> BoxFut<'_, Result<(), AppError>> {
            Box::pin(async move {
                let _guard = self.lock.lock();
                let mut list = self.read_instances();
                list.retain(|i| i.pid != pid);
                self.write_instances(&list)
            })
        }

        fn close_orphan_sidecars<'a>(
            &'a self,
            _profile: &'a AccountProfile,
        ) -> BoxFut<'a, Result<(), AppError>> {
            Box::pin(async move { Ok(()) })
        }

        fn launch_spec(&self, spec: &LaunchSpec) -> Result<(), AppError> {
            let _guard = self.lock.lock();
            let mut list = self.read_instances();
            let next_pid = list
                .iter()
                .map(|i| i.pid)
                .max()
                .unwrap_or(90_000)
                .saturating_add(1);
            let user_data_dir = spec
                .arguments
                .iter()
                .find_map(|a| a.strip_prefix("--user-data-dir="))
                .map(ToOwned::to_owned);
            let command_line = if let Some(dir) = &user_data_dir {
                format!("{} --user-data-dir=\"{dir}\"", spec.exe_path)
            } else {
                spec.exe_path.clone()
            };
            list.push(RunningInstance {
                pid: next_pid,
                user_data_dir,
                command_line,
            });
            self.write_instances(&list)
        }

        fn focus_instance(&self, pid: u32) -> Result<bool, AppError> {
            let _guard = self.lock.lock();
            Ok(self.read_instances().iter().any(|i| i.pid == pid))
        }
    }

    /// Simulated multi-model transcript adapter showing realistic Gemini, Claude, and GPT usage
    /// across both 5-hour and Weekly (7-day) windows for each sandbox profile.
    #[derive(Debug, Default)]
    pub struct SandboxTranscriptAdapter;

    impl TranscriptPort for SandboxTranscriptAdapter {
        fn load_recent_feeds(
            &self,
            _profiles: &[AccountProfile],
            now: DateTime<Utc>,
        ) -> Result<Vec<TranscriptFeed>, AppError> {
            let mut sc_steps = Vec::new();
            // 5h window: 12 Gemini (8 Neon + 4 Carbon), 4 Claude Sonnet 5.5, 2 GPT-OSS 120B
            for i in 0..8_u32 {
                sc_steps.push(demo_step(
                    now - Duration::minutes(i64::from(i) * 14 + 5),
                    "gemini-4-neon-high",
                    42_000,
                    210_000,
                    2_200,
                ));
            }
            for i in 0..4_u32 {
                sc_steps.push(demo_step(
                    now - Duration::minutes(i64::from(i) * 28 + 18),
                    "gemini-4-carbon-medium",
                    28_000,
                    145_000,
                    1_700,
                ));
            }
            for i in 0..4_u32 {
                sc_steps.push(demo_step(
                    now - Duration::minutes(i64::from(i) * 35 + 15),
                    "claude-sonnet-5-5",
                    18_000,
                    95_000,
                    1_900,
                ));
            }
            for i in 0..2_u32 {
                sc_steps.push(demo_step(
                    now - Duration::minutes(i64::from(i) * 50 + 25),
                    "gpt-oss-120b",
                    14_000,
                    60_000,
                    1_400,
                ));
            }
            // Weekly (days 2..5): +24 Neon, +12 Carbon, +8 Opus 5.5, +3 GPT-OSS 120B
            for i in 0..24_u32 {
                sc_steps.push(demo_step(
                    now - Duration::hours(i64::from(i) * 4 + 12),
                    "gemini-4-neon-high",
                    35_000,
                    180_000,
                    1_800,
                ));
            }
            for i in 0..12_u32 {
                sc_steps.push(demo_step(
                    now - Duration::hours(i64::from(i) * 8 + 16),
                    "gemini-4-carbon-medium",
                    26_000,
                    135_000,
                    1_500,
                ));
            }
            for i in 0..8_u32 {
                sc_steps.push(demo_step(
                    now - Duration::hours(i64::from(i) * 11 + 18),
                    "claude-opus-5-5",
                    22_000,
                    110_000,
                    2_600,
                ));
            }
            for i in 0..3_u32 {
                sc_steps.push(demo_step(
                    now - Duration::hours(i64::from(i) * 20 + 30),
                    "gpt-oss-120b",
                    16_000,
                    70_000,
                    1_500,
                ));
            }

            let mut trade_steps = Vec::new();
            for i in 0..9_u32 {
                trade_steps.push(demo_step(
                    now - Duration::minutes(i64::from(i) * 18 + 10),
                    "claude-sonnet-5-5",
                    20_000,
                    84_000,
                    1_700,
                ));
            }
            for i in 0..11_u32 {
                trade_steps.push(demo_step(
                    now - Duration::hours(i64::from(i) * 9 + 8),
                    "gpt-oss-120b",
                    15_000,
                    62_000,
                    1_300,
                ));
            }
            for i in 0..8_u32 {
                trade_steps.push(demo_step(
                    now - Duration::hours(i64::from(i) * 14 + 22),
                    "gemini-4-hydrogen-medium",
                    25_000,
                    90_000,
                    1_600,
                ));
            }

            let mut work_steps = Vec::new();
            for i in 0..6_u32 {
                work_steps.push(demo_step(
                    now - Duration::minutes(i64::from(i) * 22 + 8),
                    "claude-opus-5-5",
                    28_000,
                    125_000,
                    2_400,
                ));
            }
            for i in 0..28_u32 {
                work_steps.push(demo_step(
                    now - Duration::hours(i64::from(i) * 4 + 10),
                    "claude-sonnet-5-5",
                    19_000,
                    88_000,
                    1_900,
                ));
            }
            for i in 0..6_u32 {
                work_steps.push(demo_step(
                    now - Duration::hours(i64::from(i) * 16 + 15),
                    "gpt-oss-120b",
                    12_000,
                    48_000,
                    1_100,
                ));
            }

            Ok(vec![
                TranscriptFeed {
                    fixed_owner_profile_id: Some("default".to_owned()),
                    last_write_utc: now - Duration::minutes(2),
                    steps: sc_steps,
                },
                TranscriptFeed {
                    fixed_owner_profile_id: Some("trade".to_owned()),
                    last_write_utc: now - Duration::minutes(10),
                    steps: trade_steps,
                },
                TranscriptFeed {
                    fixed_owner_profile_id: Some("work-claude".to_owned()),
                    last_write_utc: now - Duration::minutes(8),
                    steps: work_steps,
                },
            ])
        }
    }

    fn demo_step(
        ts: DateTime<Utc>,
        model: &str,
        input: u64,
        cache: u64,
        output: u64,
    ) -> TranscriptStep {
        TranscriptStep {
            timestamp_utc: ts,
            is_user_turn: false,
            model: Some(model.to_owned()),
            input_tokens: input,
            cache_read_tokens: cache,
            output_tokens: output,
        }
    }
}

#[cfg(test)]
mod tests {
    use agswitch_primitives::AccountId;

    use super::*;

    #[test]
    fn os_workspace_unlink_preserves_target() -> Result<(), String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let primary_home = tmp.path().join("primary_home");
        let vault_root = tmp.path().join("vault_acc2");

        let primary_ag = primary_home.join(".gemini").join("antigravity");
        fs::create_dir_all(&primary_ag).map_err(|e| e.to_string())?;
        let precious_chat = primary_ag.join("important_chat.json");
        fs::write(&precious_chat, r#"{"ok":true}"#).map_err(|e| e.to_string())?;

        let adapter = OsWorkspaceLinkAdapter::new(primary_home);
        let profile = AccountProfile::create_isolated(
            AccountId::new("acc2").map_err(|e| e.to_string())?,
            "Acc2".to_owned(),
            String::new(),
            "#6FD8EE".to_owned(),
            vault_root.to_string_lossy().into_owned(),
        );

        adapter
            .enable_shared_mode(&profile)
            .map_err(|e| e.to_string())?;
        assert!(adapter.is_shared_mode_enabled(&profile));

        // Deleting the isolated vault MUST unlink symlinks/junctions first and preserve primary chats
        adapter
            .delete_vault_directory_safely(&profile.root_path)
            .map_err(|e| e.to_string())?;
        assert!(!vault_root.exists());
        assert!(precious_chat.exists());
        Ok(())
    }

    #[test]
    fn os_workspace_links_with_spaces_toggle_and_preserve_target() -> Result<(), String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let primary_home = tmp.path().join("Name With Space");
        let vault_root = tmp.path().join("Profiles Dir").join("Work Acc");

        let primary_skills = primary_home.join(".gemini").join("skills");
        fs::create_dir_all(&primary_skills).map_err(|e| e.to_string())?;
        let precious_skill = primary_skills.join("my skill.md");
        fs::write(&precious_skill, "keep me").map_err(|e| e.to_string())?;

        let adapter = OsWorkspaceLinkAdapter::new(primary_home);
        let profile = AccountProfile::create_isolated(
            AccountId::new("work-acc").map_err(|e| e.to_string())?,
            "Work Acc".to_owned(),
            String::new(),
            "#6FD8EE".to_owned(),
            vault_root.to_string_lossy().into_owned(),
        );

        adapter
            .enable_shared_mode(&profile)
            .map_err(|e| e.to_string())?;
        assert!(adapter.is_shared_mode_enabled(&profile));
        // The link resolves to the primary folder contents.
        let via_link = vault_root
            .join(".gemini")
            .join("skills")
            .join("my skill.md");
        assert_eq!(
            fs::read_to_string(&via_link).map_err(|e| e.to_string())?,
            "keep me"
        );

        // Disabling removes only the links and recreates empty standalone folders.
        adapter
            .disable_shared_mode(&profile)
            .map_err(|e| e.to_string())?;
        assert!(!adapter.is_shared_mode_enabled(&profile));
        assert!(!via_link.exists());
        assert!(precious_skill.exists());

        // Re-enable is idempotent, and safe deletion still preserves the primary target.
        adapter
            .enable_shared_mode(&profile)
            .map_err(|e| e.to_string())?;
        adapter
            .delete_vault_directory_safely(&profile.root_path)
            .map_err(|e| e.to_string())?;
        assert!(!vault_root.exists());
        assert!(precious_skill.exists());
        Ok(())
    }

    #[test]
    fn macos_app_bundle_resolution_matches_standard_bundles() {
        assert_eq!(
            OsProcessAdapter::macos_app_bundle_for_executable(Path::new(
                "/Applications/Antigravity.app/Contents/MacOS/Antigravity"
            )),
            Some(PathBuf::from("/Applications/Antigravity.app"))
        );
        assert_eq!(
            OsProcessAdapter::macos_app_bundle_for_executable(Path::new(
                "/Users/dev/Applications/Antigravity.app/Contents/MacOS/Antigravity"
            )),
            Some(PathBuf::from("/Users/dev/Applications/Antigravity.app"))
        );
        assert_eq!(
            OsProcessAdapter::macos_app_bundle_for_executable(Path::new(
                "/usr/local/bin/antigravity"
            )),
            None
        );
        assert_eq!(
            OsProcessAdapter::macos_app_bundle_for_executable(Path::new(
                r"C:\Programs\antigravity\Antigravity.exe"
            )),
            None
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_legacy_keychains_symlink_is_unlinked_safely_and_never_created() -> Result<(), String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let primary_home = tmp.path().join("primary_home");
        let vault_root = tmp.path().join("vault_trade");

        let primary_kc = primary_home.join("Library").join("Keychains");
        fs::create_dir_all(&primary_kc).map_err(|e| e.to_string())?;
        let login_kc_marker = primary_kc.join("login.keychain-db.marker");
        fs::write(&login_kc_marker, "do-not-delete").map_err(|e| e.to_string())?;

        let adapter = OsWorkspaceLinkAdapter::new(primary_home);
        let profile = AccountProfile::create_isolated(
            AccountId::new("trade").map_err(|e| e.to_string())?,
            "Trade".to_owned(),
            String::new(),
            "#6FD8EE".to_owned(),
            vault_root.to_string_lossy().into_owned(),
        );

        // Fresh profile MUST NOT link to primary Library/Keychains (keeps OAuth logins isolated)
        adapter
            .ensure_os_runtime_links(&profile)
            .map_err(|e| e.to_string())?;
        let link_path = vault_root.join("Library").join("Keychains");
        assert!(!link_path.exists());
        assert!(!OsWorkspaceLinkAdapter::is_link_or_reparse_point(&link_path));

        // Legacy v0.1.2 symlink pointing to primary Keychains MUST be cleanly unlinked without touching target
        let profile_lib = vault_root.join("Library");
        fs::create_dir_all(&profile_lib).map_err(|e| e.to_string())?;
        OsWorkspaceLinkAdapter::create_dir_link(&link_path, &primary_kc)
            .map_err(|e| e.to_string())?;
        assert!(OsWorkspaceLinkAdapter::is_link_or_reparse_point(&link_path));

        adapter
            .ensure_os_runtime_links(&profile)
            .map_err(|e| e.to_string())?;
        assert!(!OsWorkspaceLinkAdapter::is_link_or_reparse_point(&link_path));
        assert!(!link_path.exists());
        assert!(login_kc_marker.exists());

        // Real non-symlink Library/Keychains directory must never be touched
        fs::create_dir_all(&link_path).map_err(|e| e.to_string())?;
        let real_marker = link_path.join("local-only.marker");
        fs::write(&real_marker, "keep").map_err(|e| e.to_string())?;
        adapter
            .ensure_os_runtime_links(&profile)
            .map_err(|e| e.to_string())?;
        assert!(real_marker.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn unix_shell_home_bridge_writes_safely_and_respects_user_files() -> Result<(), String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let primary_home = tmp.path().join("o'brien home");
        let vault_root = tmp.path().join("vault_gn");
        fs::create_dir_all(&primary_home).map_err(|e| e.to_string())?;
        let primary_zshenv = primary_home.join(".zshenv");
        fs::write(&primary_zshenv, "# primary user zshenv\n").map_err(|e| e.to_string())?;

        let adapter = OsWorkspaceLinkAdapter::new(primary_home.clone());
        let profile = AccountProfile::create_isolated(
            AccountId::new("gn").map_err(|e| e.to_string())?,
            "GN".to_owned(),
            String::new(),
            "#6FD8EE".to_owned(),
            vault_root.to_string_lossy().into_owned(),
        );

        adapter
            .ensure_os_runtime_links(&profile)
            .map_err(|e| e.to_string())?;

        let zshenv_path = vault_root.join(".zshenv");
        let bash_profile_path = vault_root.join(".bash_profile");
        let bashrc_path = vault_root.join(".bashrc");
        assert!(zshenv_path.is_file());
        assert!(bash_profile_path.is_file());
        assert!(bashrc_path.is_file());

        let zshenv = fs::read_to_string(&zshenv_path).map_err(|e| e.to_string())?;
        assert!(zshenv.starts_with(SHELL_BRIDGE_HEADER));
        assert!(zshenv.contains("o'\\''brien home"));
        assert!(zshenv.contains("ANTIGRAVITY_AGENT"));
        assert!(zshenv.contains("-t 0 && -t 1"));
        assert!(zshenv.contains("ZSH_EXECUTION_STRING"));
        assert!(zshenv.contains("unset ZDOTDIR"));

        // User-authored dotfile without AGY Swap header MUST NOT be overwritten
        fs::write(&bashrc_path, "# custom user bashrc\n").map_err(|e| e.to_string())?;
        adapter
            .ensure_os_runtime_links(&profile)
            .map_err(|e| e.to_string())?;
        let bashrc = fs::read_to_string(&bashrc_path).map_err(|e| e.to_string())?;
        assert_eq!(bashrc, "# custom user bashrc\n");

        // Symlinked dotfile pointing into primary home MUST NEVER be written through
        fs::remove_file(&zshenv_path).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(&primary_zshenv, &zshenv_path).map_err(|e| e.to_string())?;
        adapter
            .ensure_os_runtime_links(&profile)
            .map_err(|e| e.to_string())?;
        let primary_after = fs::read_to_string(&primary_zshenv).map_err(|e| e.to_string())?;
        assert_eq!(primary_after, "# primary user zshenv\n");

        // Deleting the isolated vault MUST preserve primary_home/.zshenv untouched (Rule R1)
        adapter
            .delete_vault_directory_safely(&profile.root_path)
            .map_err(|e| e.to_string())?;
        assert!(!vault_root.exists());
        assert_eq!(
            fs::read_to_string(&primary_zshenv).map_err(|e| e.to_string())?,
            "# primary user zshenv\n"
        );
        Ok(())
    }
}
