//! Setup-time probes of the user's `agy` CLI: binary presence and login
//! state. `agy` owns its own auth (OS keyring + browser sign-in, token at
//! `~/.gemini/antigravity-cli/`): this crate never reads, copies, or
//! forwards any credential material — it only probes whether a login
//! exists and fails closed otherwise.
//!
//! Login probe design (all verified against `agy` 1.2.16 behaviour):
//! * `agy models` is unauthenticated (works with an empty HOME), so it only
//!   proves the binary runs — never login state.
//! * An empty-`HOME` `agy -p` run can never see the real login (token file at
//!   `~/.gemini/antigravity-cli/` plus the OS keyring), so it always prints
//!   the Google OAuth URL, calls `xdg-open` (the stray Firefox window), waits
//!   out the OAuth timeout and fails — even when the user is logged in. The
//!   probe therefore stages a fresh HOME holding just a symlink to the token
//!   file plus the skeleton `settings.json` (the same staging the chat path
//!   uses, verified to authenticate and answer) — never the real HOME.
//! * Fail-closed ordering: no token file means logged out with no spawn at
//!   all (no browser, no wait). Otherwise one lightweight staged-HOME `agy -p`
//!   run with stdin `/dev/null`, a short timeout, and the browser neutralized
//!   (`BROWSER=/bin/true` plus empty `DISPLAY`/`WAYLAND_DISPLAY` so `xdg-open`
//!   can never reach Firefox) confirms the login still answers. Anything
//!   unexpected degrades to "unknown", never to "logged in".

use std::path::PathBuf;

/// `agy` is missing (or not on PATH): install hint, never a spawn panic.
#[cfg(not(windows))]
pub const INSTALL_HINT: &str = "`agy` not found on PATH. Install it with \
    `curl -fsSL https://antigravity.google/cli/install.sh | bash`, then run \
    `agy login`. Override the binary with AGY_SUB_COMMAND=/path/to/agy.";
#[cfg(windows)]
pub const INSTALL_HINT: &str = "`agy` not found on PATH. Install it in PowerShell with \
    `irm https://antigravity.google/cli/install.ps1 | iex`, then run \
    `agy login`. Override the binary with AGY_SUB_COMMAND=C:\\path\\to\\agy.exe.";
/// `agy` is present but has no usable login here.
pub const LOGIN_HINT: &str =
    "Antigravity is not signed in. Run `agy login` in your terminal, then retry.";

fn env_override() -> Option<String> {
    std::env::var("AGY_SUB_COMMAND")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var("ANTIGRAVITY_SUB_COMMAND")
                .ok()
                .filter(|v| !v.is_empty())
        })
}

/// Resolve the `agy` binary: explicit override, then PATH.
pub fn resolve_command() -> Option<String> {
    if let Some(v) = env_override() {
        return Some(v);
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for name in ["agy", "agy.exe", "agy.cmd"] {
            let p: PathBuf = dir.join(name);
            if p.is_file() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// Fail-closed auth env: a set value would redirect the subscription bearer
/// somewhere else (gateway/proxy override) or switch the backend to
/// API-key/Vertex/Cloud auth instead of the user's subscription login.
pub fn conflicting_env() -> Option<String> {
    for key in [
        "AGY_LLM_GATEWAY_URL",
        "AGY_LLM_GATEWAY_API_KEY",
        "AGY_LLM_GATEWAY_PROXY_URL",
        "AGY_LLM_GATEWAY_MODELS",
        "AGY_LLM_GATEWAY_HEADERS",
        "AGY_LLM_GATEWAY_CA_CERT",
        "AGY_LLM_GATEWAY_WIRE_PROTOCOL",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_GEMINI_BASE_URL",
        "GOOGLE_CLOUD_PROJECT",
        "GOOGLE_GENAI_USE_VERTEXAI",
        "GOOGLE_GENAI_USE_ENTERPRISE",
    ] {
        if std::env::var_os(key).is_some() {
            return Some(key.to_string());
        }
    }
    None
}

/// Child env for every spawn: never inherit a conflicting value, always
/// quiet the CLI's nonessential traffic.
pub fn keyring_off(home: &std::path::Path) -> (String, String) {
    (
        "DBUS_SESSION_BUS_ADDRESS".to_string(),
        format!("unix:path={}", home.join("no-bus").display()),
    )
}

/// `agy` reads and writes its login as a file under its home when this is
/// set, instead of the OS credential store. Windows has no D-Bus switch, so
/// this is the only way to pin a child to a staged token file there.
pub const FILE_TOKEN_STORAGE: &str = "AGY_CLI_FORCE_FILE_TOKEN_STORAGE";

/// Env that pins an `agy` child to the token file under `home` (when one is
/// there) instead of the ambient OS credential store.
pub fn account_env(home: &std::path::Path) -> Vec<(String, String)> {
    if crate::accounts::token_of(home).is_none() {
        return Vec::new();
    }
    vec![
        keyring_off(home),
        (FILE_TOKEN_STORAGE.to_string(), "1".to_string()),
    ]
}

/// The user's home: `HOME`, then `USERPROFILE` (a native Windows process
/// often carries only the latter).
pub fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(std::path::PathBuf::from)
}

/// Env that relocates a child `agy`'s state tree to `home`. Unix `agy`
/// reads `HOME`; the Windows build reads `USERPROFILE` (and refuses to start
/// without it), so both are set there.
pub fn staged_home_env(home: &std::path::Path) -> Vec<(String, String)> {
    let value = home.display().to_string();
    let mut out = vec![("HOME".to_string(), value.clone())];
    if cfg!(windows) {
        out.push(("USERPROFILE".to_string(), value));
    }
    out
}

/// Keeps a console-subsystem child from opening its own console window on
/// Windows when the host runs the plugin detached. No-op off Windows.
#[cfg(windows)]
pub fn hide_console(cmd: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW)
}

#[cfg(not(windows))]
pub fn hide_console(cmd: &mut std::process::Command) -> &mut std::process::Command {
    cmd
}

pub fn child_env() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            ![
                "AGY_LLM_GATEWAY_URL",
                "AGY_LLM_GATEWAY_API_KEY",
                "AGY_LLM_GATEWAY_PROXY_URL",
                "AGY_LLM_GATEWAY_MODELS",
                "AGY_LLM_GATEWAY_HEADERS",
                "AGY_LLM_GATEWAY_CA_CERT",
                "AGY_LLM_GATEWAY_WIRE_PROTOCOL",
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "GOOGLE_GEMINI_BASE_URL",
                "GOOGLE_CLOUD_PROJECT",
                "GOOGLE_GENAI_USE_VERTEXAI",
                "GOOGLE_GENAI_USE_ENTERPRISE",
            ]
            .contains(&k.as_str())
        })
        .collect();
    for (k, v) in [
        ("AGY_CLI_DISABLE_AUTO_UPDATE", "1"),
        ("AGY_CLI_DISABLE_INPUT_MODE_REASSERT", "1"),
    ] {
        if !out.iter().any(|(k2, _)| k2 == k) {
            out.push((k.to_string(), v.to_string()));
        }
    }
    out
}

/// Login state. `Unknown` degrades to the pinned catalog, never to a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginState {
    LoggedIn,
    LoggedOut,
    Unknown,
}

/// Probe login state with a staged-HOME `agy -p` run.
///
/// The probe stages a fresh HOME holding just a symlink to the user's `agy`
/// OAuth token file plus the skeleton `settings.json` (the same staging the
/// chat path uses, verified to authenticate and answer) — never the user's
/// real HOME, so probes write nothing to, read nothing from, and disturb
/// nothing in the real credential store or conversation history.
/// * no token file → logged out with no spawn (no browser, no OAuth wait).
/// * staged run exits 0 → logged in (the OS credential store answered).
/// * staged run exits nonzero → logged out.
/// * timeout / spawn failure / anything unexpected → `Unknown`.
///
/// The browser is neutralized (`BROWSER=/bin/true` plus empty
/// `DISPLAY`/`WAYLAND_DISPLAY`, stdin `/dev/null`) so a stale login can
/// never pop a Firefox OAuth page out of a background probe — even though
/// `agy` calls `xdg-open` directly, `xdg-open` with no display and
/// `BROWSER=/bin/true` exits without touching Firefox.
///
/// `AGY_SUB_PROBE_TIMEOUT_SECS` overrides the default 30s (tests use 1s…5s).
///
/// The probe is a billed `agy -p hi` prompt, so a confirmed `LoggedIn` is
/// remembered for the sidecar's lifetime; `LoggedOut`/`Unknown` are never
/// cached so a fresh login is picked up on the next probe.
pub fn probe_login() -> LoginState {
    // No token file and no keyring: logged out without spawning (and
    // without any browser). The probe never reads token bytes; it only
    // checks the file exists, then lets the user's own CLI answer through
    // the staged symlink. A remembered login is checked only after the
    // auth store: a removed credential must read as logged out, not as
    // the cached answer.
    if !crate::agy::has_auth_store() {
        return LoginState::LoggedOut;
    }
    static LOGGED_IN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if LOGGED_IN.load(std::sync::atomic::Ordering::Relaxed) {
        return LoginState::LoggedIn;
    }
    let binary = match resolve_command() {
        Some(b) => b,
        None => return LoginState::Unknown,
    };
    if crate::accounts::all_signed_out() {
        return LoginState::LoggedOut;
    }
    let stage = match tempfile::Builder::new().prefix("agy-sub-probe-").tempdir() {
        Ok(stage) => stage,
        Err(_) => return LoginState::Unknown,
    };
    let home = stage.path().to_path_buf();
    let cli_dir = home.join(".gemini").join("antigravity-cli");
    if std::fs::create_dir_all(&cli_dir).is_err() {
        return LoginState::Unknown;
    }
    if let Some(token_src) = crate::agy::use_token(None)
        && crate::agy::stage_token(&token_src, &cli_dir).is_err()
    {
        return LoginState::Unknown;
    }
    if let Some(bin_src) = home_dir()
        .map(|h| h.join(".gemini/antigravity-cli/bin"))
        .filter(|p| p.is_dir())
    {
        let _ = crate::agy::link(&bin_src, &cli_dir.join("bin"));
    }
    if std::fs::write(
        cli_dir.join("settings.json"),
        r#"{"toolPermission":"request-review"}"#,
    )
    .is_err()
    {
        return LoginState::Unknown;
    }
    let _ = std::fs::write(cli_dir.join("last_check.timestamp"), b"");
    let timeout_secs: u64 = std::env::var("AGY_SUB_PROBE_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(15);
    let mut cmd = std::process::Command::new(&binary);
    hide_console(&mut cmd);
    let mut child = match cmd
        .args([
            "--disable-slash-commands",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "-p",
            "",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .envs(child_env())
        .envs(staged_home_env(&home))
        .envs(account_env(&home))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("BROWSER", "/bin/true")
        .env("DISPLAY", "")
        .env("WAYLAND_DISPLAY", "")
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return LoginState::Unknown,
    };
    let status = wait_timeout(&mut child, std::time::Duration::from_secs(timeout_secs));
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        return LoginState::LoggedOut;
    }
    let state = match status {
        Some(Ok(s)) if s.success() => LoginState::LoggedIn,
        Some(Ok(_)) => LoginState::LoggedOut,
        _ => LoginState::Unknown,
    };
    if matches!(state, LoginState::LoggedIn) {
        LOGGED_IN.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    state
}

const SIGNED_IN_RECHECK: std::time::Duration = std::time::Duration::from_secs(600);

pub fn ambient_signed_out(max_age: std::time::Duration) -> bool {
    static LAST: std::sync::Mutex<Option<(bool, std::time::Instant)>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((out, at)) = *last
        && at.elapsed() < if out { max_age } else { SIGNED_IN_RECHECK }
    {
        return out;
    }
    let out = ambient_status_says_signed_out();
    *last = Some((out, std::time::Instant::now()));
    out
}

fn ambient_status_says_signed_out() -> bool {
    let Some(binary) = resolve_command() else {
        return false;
    };
    let Ok(stage) = tempfile::Builder::new().prefix("agy-sub-status-").tempdir() else {
        return false;
    };
    if let Some(token) = crate::agy::credential_file() {
        let cli_dir = stage.path().join(".gemini").join("antigravity-cli");
        if std::fs::create_dir_all(&cli_dir).is_err()
            || crate::agy::stage_token(&token, &cli_dir).is_err()
        {
            return false;
        }
    }
    status_says_signed_out(&binary, stage.path())
}

pub fn sign_in_args(binary: &str) -> &'static [&'static str] {
    let mut cmd = std::process::Command::new(binary);
    let has_login = hide_console(&mut cmd)
        .args(["login", "--help"])
        .env_clear()
        .envs(child_env())
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|out| {
            let mut text = out.stdout;
            text.extend(out.stderr);
            String::from_utf8_lossy(&text).contains("--no-browser")
        });
    let remote = std::env::var_os("SSH_CONNECTION").is_some_and(|v| !v.is_empty());
    match (has_login, remote) {
        (true, false) => &["login"],
        (true, true) => &["login", "--no-browser"],
        (false, _) => &["-p", "/usage"],
    }
}

fn status_says_signed_out(binary: &str, home: &std::path::Path) -> bool {
    let mut cmd = std::process::Command::new(binary);
    hide_console(&mut cmd);
    let Ok(mut child) = cmd
        .args(["login", "--status"])
        .env_clear()
        .envs(child_env())
        .envs(staged_home_env(home))
        .envs(account_env(home))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
    else {
        return false;
    };
    match wait_timeout(&mut child, std::time::Duration::from_secs(10)) {
        Some(Ok(status)) if !status.success() => {
            let mut text = String::new();
            if let Some(mut err) = child.stderr.take() {
                let _ = std::io::Read::read_to_string(&mut err, &mut text);
            }
            text.contains("not signed in")
        }
        Some(_) => false,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            false
        }
    }
}

fn wait_timeout(
    child: &mut std::process::Child,
    timeout: std::time::Duration,
) -> Option<std::io::Result<std::process::ExitStatus>> {
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(Ok(status)),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Some(Err(e)),
        }
    }
}

#[path = "setup_tests.rs"]
#[cfg(test)]
mod tests;
