//! Live model discovery: `agy models` prints the routable `--model` ids
//! and their display names as `id<TAB>name` rows on stdout (the fetch
//! spinner goes to stderr, so stdout is a clean TSV). The subcommand is
//! unauthenticated — it answers with an empty HOME, verified on agy
//! 1.3.1 — so discovery needs only the binary: no token, no staging.
//! Because the listing is a network fetch (~seconds), results are
//! cached: a fresh cache is served directly, a stale one is served while
//! a background refresh runs, and a failed fetch simply leaves the
//! pinned table in charge — stale beats dead.
//!
//! `AGY_SUB_MODELS_FILE` replaces the spawn entirely with a TSV file of
//! the same `id<TAB>name` shape — for air-gapped setups and for tests,
//! which can pin a deterministic "live" list without a real `agy`.
//! `AGY_SUB_MODELS_TTL_SECS` (default 300) sets cache freshness and
//! `AGY_SUB_MODELS_TIMEOUT_SECS` (default 10) the child budget.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// One `agy models` row: a routable `--model` id plus its display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredModel {
    pub id: String,
    pub name: String,
}

/// Last-good listing plus fetch bookkeeping: `attempted` rate-limits
/// retries so a dead CLI or dead network cannot cost a child spawn on
/// every turn, and `refreshing` dedupes background fetches.
#[derive(Default)]
struct Cache {
    home: Option<PathBuf>,
    fetched: Option<(Instant, Vec<DiscoveredModel>)>,
    attempted: Option<Instant>,
    refreshing: bool,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    home: None,
    fetched: None,
    attempted: None,
    refreshing: false,
});

/// Minimum spacing between fetch attempts when the last one produced
/// nothing (no binary, timeout, garbage stdout).
const RETRY: Duration = Duration::from_secs(30);

fn lock() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

fn ttl() -> Duration {
    Duration::from_secs(
        std::env::var("AGY_SUB_MODELS_TTL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300),
    )
}

fn timeout() -> Duration {
    Duration::from_secs(
        std::env::var("AGY_SUB_MODELS_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(10),
    )
}

/// The live model list, or `None` when discovery cannot answer (no `agy`
/// on PATH, fetch failed, no usable rows): callers then fall back to the
/// pinned table. Cold callers pay one bounded fetch — their own, or a
/// wait on an in-flight one (the startup warmer) so the first real call
/// still answers live; warm callers never block — stale data is served
/// while a refresh runs.
pub fn live() -> Option<Vec<DiscoveredModel>> {
    live_with(false)
}

pub fn live_fresh() -> Option<Vec<DiscoveredModel>> {
    live_with(true)
}

fn live_with(prefer_fresh: bool) -> Option<Vec<DiscoveredModel>> {
    if let Some(models) = file_override() {
        return Some(models);
    }
    let home = crate::accounts::probe_home();
    let wait_deadline = Instant::now() + timeout() + Duration::from_secs(2);
    loop {
        let mut c = lock();
        if c.home != home {
            c.home = home.clone();
            c.fetched = None;
            c.attempted = None;
            c.refreshing = false;
        }
        let stale = match &c.fetched {
            Some((at, models)) if at.elapsed() < ttl() => return Some(models.clone()),
            Some((_, models)) => Some(models.clone()),
            None => None,
        };
        if !prefer_fresh && let Some(models) = stale {
            kick_refresh(&mut c, home);
            return Some(models);
        }
        if c.refreshing {
            if Instant::now() < wait_deadline {
                drop(c);
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            c.refreshing = false;
        }
        if c.attempted.is_some_and(|t| t.elapsed() < RETRY) {
            return stale;
        }
        c.attempted = Some(Instant::now());
        c.refreshing = true;
        drop(c);
        let got = fetch_in(home.as_deref(), timeout());
        let mut c = lock();
        if c.home == home {
            c.refreshing = false;
            if let Some(models) = &got {
                c.fetched = Some((Instant::now(), models.clone()));
            }
        }
        return got.or(stale);
    }
}

/// Refresh the stale cache without making the caller wait. Rate-limited
/// like the cold path; a failure just keeps the stale rows.
fn kick_refresh(c: &mut Cache, home: Option<PathBuf>) {
    if c.refreshing || c.attempted.is_some_and(|t| t.elapsed() < RETRY) {
        return;
    }
    c.refreshing = true;
    c.attempted = Some(Instant::now());
    std::thread::spawn(move || {
        let got = fetch_in(home.as_deref(), timeout());
        let mut c = lock();
        if c.home == home {
            c.refreshing = false;
            if let Some(models) = got {
                c.fetched = Some((Instant::now(), models));
            }
        }
    });
}

/// `AGY_SUB_MODELS_FILE` — a TSV file of `id<TAB>name` rows standing in
/// for `agy models`. Read on every call (it is a dev/test knob, and a
/// live edit should take effect immediately); unreadable or row-less
/// files count as "no override", not as a failure — the spawn path then
/// runs as usual.
fn file_override() -> Option<Vec<DiscoveredModel>> {
    let path = std::env::var_os("AGY_SUB_MODELS_FILE")?;
    let text = std::fs::read_to_string(path).ok()?;
    let parsed = parse_tsv(&text);
    (!parsed.is_empty()).then_some(parsed)
}

/// `agy models` → parsed rows. Any failure (missing binary, nonzero
/// exit, timeout, empty stdout) is `None` — the caller falls back to the
/// pinned table. Real HOME is used deliberately: the listing is
/// unauthenticated but may be account-scoped, and a signed-in user must
/// see their own routes. The browser is neutralized anyway so a CLI that
/// ever decided to authenticate could not pop a window mid-fetch.
fn fetch_for_home(home: Option<&Path>, timeout: Duration) -> Option<Vec<DiscoveredModel>> {
    let out = capture_in(&["models"], timeout, home)?;
    let parsed = parse_tsv(&out);
    (!parsed.is_empty()).then_some(parsed)
}

fn fetch_in(home: Option<&Path>, timeout: Duration) -> Option<Vec<DiscoveredModel>> {
    if let Some(models) = fetch_for_home(home, timeout) {
        return Some(models);
    }
    if home.is_some() {
        return fetch_for_home(None, timeout);
    }
    None
}

#[cfg_attr(not(test), allow(dead_code))]
fn fetch(timeout: Duration) -> Option<Vec<DiscoveredModel>> {
    fetch_in(crate::accounts::probe_home().as_deref(), timeout)
}

pub fn capture(args: &[&str], timeout: Duration) -> Option<String> {
    capture_in(args, timeout, None)
}

pub fn capture_in(args: &[&str], timeout: Duration, home: Option<&Path>) -> Option<String> {
    let binary = crate::setup::resolve_command()?;
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .envs(home.map_or_else(crate::setup::child_env, |h| {
            let mut env = crate::setup::child_env();
            env.retain(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "HOME" | "XDG_CONFIG_HOME" | "XDG_DATA_HOME" | "XDG_CACHE_HOME"
                )
            });
            env.push(("HOME".to_string(), h.display().to_string()));
            env.push((
                "XDG_CONFIG_HOME".to_string(),
                h.join(".config").display().to_string(),
            ));
            env.push((
                "XDG_DATA_HOME".to_string(),
                h.join(".local/share").display().to_string(),
            ));
            env.push((
                "XDG_CACHE_HOME".to_string(),
                h.join(".cache").display().to_string(),
            ));
            if let Some(pair) = crate::setup::account_env(h) {
                env.retain(|(k, _)| k != &pair.0);
                env.push(pair);
            }
            env
        }))
        // Insurance against an auth flow: `agy` calls `xdg-open`
        // directly (ignores `BROWSER`), and `xdg-open` with no display
        // and `BROWSER=/bin/true` exits without touching Firefox.
        .env("BROWSER", "/bin/true")
        .env("DISPLAY", "")
        .env("WAYLAND_DISPLAY", "")
        .spawn()
        .ok()?;
    // Read stdout on a pump thread: the parent never waits on a child
    // that is itself blocked writing to a full pipe.
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let buf = match rx.recv_timeout(timeout) {
        Ok(buf) => buf,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    // stdout hit EOF: the child is exiting (or gone). Give it a beat to
    // report its status, then treat a still-running child as failed.
    let deadline = Instant::now() + Duration::from_secs(2);
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => break false,
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    if !ok {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// `agy models` stdout → rows. Tolerant: blank lines and non-row noise
/// (a warning or the spinner line, if it ever leaked to stdout) are
/// skipped. A row is `id<TAB>name`; the id must be a single
/// whitespace-free token carrying a digit — every `agy` id does
/// (`gemini-3.8-flash-low`), which keeps word-shaped noise out.
pub fn parse_tsv(out: &str) -> Vec<DiscoveredModel> {
    let mut rows = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (id, name) = match line.split_once('\t') {
            Some((id, name)) => (id.trim(), name.trim()),
            None => (line, ""),
        };
        if id.is_empty()
            || id.chars().any(char::is_whitespace)
            || !id.contains('-')
            || !id.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.'
            })
        {
            continue;
        }
        rows.push(DiscoveredModel {
            id: id.to_string(),
            name: name.to_string(),
        });
    }
    rows
}

#[cfg(test)]
pub(crate) fn reset_cache() {
    *lock() = Cache::default();
}

#[path = "discover_tests.rs"]
#[cfg(test)]
mod tests;
