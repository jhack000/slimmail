//! OpenAI's Secure MCP Tunnel, run by the app itself, so ChatGPT can use the
//! MCP server without this computer being reachable from the internet.
//! `tunnel-client` (<https://github.com/openai/tunnel-client>) connects out to
//! OpenAI, picks up ChatGPT's requests and passes them to our own endpoint on
//! 127.0.0.1.
//!
//! It is a child of the app: started when the user turns it on, restarted when
//! it stops, and gone when the app is (see [`super::child`]). The OpenAI key
//! stays in the OS keyring and reaches the child through its environment only.
//! What the child presents to us is a token made up for each start, which
//! opens a narrower door than the user's own token does (`tools::Caller`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::oneshot;

use super::child::{self, Confined};
use super::wake::{WakeDelivery, WakeSubscription};
use crate::Core;
use crate::accounts::credentials::Slot;
use crate::error::{CoreError, Result};

const RELEASE: &str = "https://api.github.com/repos/openai/tunnel-client/releases/latest";
const SUMS: &str = "SHA256SUMS.txt";
const EXE: &str = if cfg!(windows) {
    "tunnel-client.exe"
} else {
    "tunnel-client"
};
const MAX_DOWNLOAD: usize = 200 * 1024 * 1024;
const MAX_LOG: u64 = 5 * 1024 * 1024;
/// Seconds before each restart; back to the first after [`STABLE`].
const BACKOFF: [u64; 6] = [2, 10, 30, 60, 120, 300];
const STABLE: Duration = Duration::from_secs(600);
/// The child reads its secrets from these variables (named on its command
/// line, so the values never are).
const KEY_VAR: &str = "SLIM_EMAIL_TUNNEL_KEY";
const AUTH_VAR: &str = "SLIM_EMAIL_TUNNEL_AUTH";

/// Everything Settings shows about the tunnel.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTunnelStatus {
    /// off | setup (something is missing) | starting | connected | error
    pub state: &'static str,
    pub error: Option<String>,
    pub key_set: bool,
    /// Installed tunnel-client release, e.g. "v0.0.23".
    pub version: Option<String>,
    pub restarts: u32,
    pub subscriptions: Vec<WakeSubscription>,
    pub deliveries: Vec<WakeDelivery>,
}

/// What the running child was started with.
#[derive(Clone, PartialEq)]
struct Config {
    tunnel_id: String,
    port: u16,
}

struct Session {
    config: Config,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Live {
    child: Option<Confined>,
    connected: bool,
    error: Option<String>,
    restarts: u32,
}

#[derive(Default)]
pub(super) struct TunnelState {
    session: tokio::sync::Mutex<Option<Session>>,
    installing: tokio::sync::Mutex<()>,
    live: Mutex<Live>,
    /// The token the current child presents to our endpoint.
    token: Mutex<Option<String>>,
    /// Whether the keyring holds an OpenAI key, once it has told us.
    key_set: Mutex<Option<bool>>,
    /// The app is on its way out: start nothing new.
    closing: AtomicBool,
}

impl TunnelState {
    /// Whether ChatGPT can reach us right now.
    pub(super) fn connected(&self) -> bool {
        self.live.lock().unwrap().connected
    }

    #[cfg(test)]
    pub(super) fn pretend(&self, connected: bool) {
        self.live.lock().unwrap().connected = connected;
    }

    pub(super) fn accepts(&self, presented: &str) -> bool {
        let token = self.token.lock().unwrap();
        token
            .as_deref()
            .is_some_and(|token| super::token_eq(presented, token))
    }
}

/// `tunnel_` and what follows it, as the OpenAI platform shows it.
fn valid_id(id: &str) -> bool {
    id.strip_prefix("tunnel_").is_some_and(|rest| {
        (8..=128).contains(&rest.len())
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

fn valid_key(key: &str) -> bool {
    key.starts_with("sk-")
        && (20..=1024).contains(&key.len())
        && key.bytes().all(|b| b.is_ascii_graphic())
}

struct Files {
    dir: PathBuf,
}

impl Files {
    fn bin(&self) -> PathBuf {
        self.dir.join("bin")
    }
    fn exe(&self) -> PathBuf {
        self.bin().join(EXE)
    }
    fn log(&self) -> PathBuf {
        self.dir.join("tunnel-client.log")
    }
    fn health(&self) -> PathBuf {
        self.dir.join("health-url.txt")
    }
    fn pid(&self) -> PathBuf {
        self.dir.join("tunnel-client.pid")
    }
    fn version(&self) -> Option<String> {
        if !self.exe().is_file() {
            return None;
        }
        let text = std::fs::read_to_string(self.bin().join("VERSION")).ok()?;
        Some(text.trim().to_string())
    }
}

impl Core {
    fn tunnel_files(&self) -> Files {
        Files {
            dir: self.paths.data_dir.join("tunnel"),
        }
    }

    async fn tunnel_key_set(&self) -> bool {
        if let Some(known) = *self.mcp.tunnel.key_set.lock().unwrap() {
            return known;
        }
        let found = match self.credentials().load_async(0, Slot::McpTunnelKey).await {
            Ok(key) => !key.is_empty(),
            Err(CoreError::Auth(_)) => false,
            // Locked, or not up yet after a login: not an answer to remember.
            // Say yes, so the supervisor starts and keeps asking.
            Err(_) => return true,
        };
        *self.mcp.tunnel.key_set.lock().unwrap() = Some(found);
        found
    }

    pub async fn mcp_tunnel_status(&self) -> Result<McpTunnelStatus> {
        let settings = self.get_settings().await?;
        let key_set = self.tunnel_key_set().await;
        let version = self.tunnel_files().version();
        let (subscriptions, deliveries) = self.mcp_wake_report().await?;
        let on = settings.mcp_enabled && settings.mcp_tunnel_enabled;
        let ready = key_set && version.is_some() && valid_id(settings.mcp_tunnel_id.trim());
        let live = self.mcp.tunnel.live.lock().unwrap();
        let state = if !on {
            "off"
        } else if !ready {
            "setup"
        } else if live.connected {
            "connected"
        } else if live.error.is_some() {
            "error"
        } else {
            "starting"
        };
        Ok(McpTunnelStatus {
            state,
            error: live.error.clone().filter(|_| state == "error"),
            key_set,
            version,
            restarts: live.restarts,
            subscriptions,
            deliveries,
        })
    }

    /// Keep a new OpenAI key, or forget the stored one when `key` is empty.
    pub async fn mcp_tunnel_set_key(&self, key: String) -> Result<()> {
        let key = key.trim().to_string();
        if key.is_empty() {
            self.credentials()
                .delete_async(0, Slot::McpTunnelKey)
                .await?;
        } else {
            if !valid_key(&key) {
                return Err(CoreError::Other(
                    "That doesn't look like an OpenAI API key (sk-...).".into(),
                ));
            }
            self.credentials()
                .store_async(0, Slot::McpTunnelKey, key.clone())
                .await?;
        }
        *self.mcp.tunnel.key_set.lock().unwrap() = Some(!key.is_empty());
        self.mcp_tunnel_restart().await
    }

    /// Start again with the current settings and key, if the tunnel is on.
    pub async fn mcp_tunnel_restart(&self) -> Result<()> {
        let mut session = self.mcp.tunnel.session.lock().await;
        self.tunnel_stop(&mut session).await;
        self.tunnel_start(&mut session).await
    }

    /// Start, stop or restart the tunnel to match the saved settings; nothing
    /// happens when it already does.
    pub(super) async fn mcp_tunnel_apply(&self) -> Result<()> {
        let mut session = self.mcp.tunnel.session.lock().await;
        recover_bin(&self.tunnel_files().bin()).await;
        let wanted = self.tunnel_config().await?;
        if session.as_ref().map(|s| &s.config) == wanted.as_ref() {
            return Ok(());
        }
        self.tunnel_stop(&mut session).await;
        self.tunnel_start(&mut session).await
    }

    /// How the tunnel should run, or `None` when it should not or cannot.
    async fn tunnel_config(&self) -> Result<Option<Config>> {
        let settings = self.get_settings().await?;
        let tunnel_id = settings.mcp_tunnel_id.trim().to_string();
        if !settings.mcp_enabled || !settings.mcp_tunnel_enabled || !valid_id(&tunnel_id) {
            return Ok(None);
        }
        // Without a listening server there is nothing to lead to.
        let Some(port) = self.mcp.running.lock().await.as_ref().map(|r| r.port) else {
            return Ok(None);
        };
        if self.tunnel_files().version().is_none() || !self.tunnel_key_set().await {
            return Ok(None);
        }
        Ok(Some(Config { tunnel_id, port }))
    }

    async fn tunnel_stop(&self, session: &mut Option<Session>) {
        if let Some(old) = session.take() {
            let _ = old.stop.send(());
            let _ = old.task.await;
        }
        *self.mcp.tunnel.token.lock().unwrap() = None;
        *self.mcp.tunnel.live.lock().unwrap() = Live::default();
    }

    async fn tunnel_start(&self, session: &mut Option<Session>) -> Result<()> {
        if self.mcp.tunnel.closing.load(Ordering::SeqCst) {
            return Ok(());
        }
        let Some(config) = self.tunnel_config().await? else {
            return Ok(());
        };
        let token = super::new_token();
        *self.mcp.tunnel.token.lock().unwrap() = Some(token.clone());
        let (stop, stopped) = oneshot::channel();
        let task = self
            .tasks
            .spawn(supervise(self.clone(), config.clone(), token, stopped));
        *session = Some(Session { config, stop, task });
        Ok(())
    }

    /// End the child at once, without waiting: the app is exiting.
    pub fn mcp_tunnel_shutdown(&self) {
        self.mcp.tunnel.closing.store(true, Ordering::SeqCst);
        if let Some(running) = &mut self.mcp.tunnel.live.lock().unwrap().child {
            let _ = running.child.start_kill();
        }
    }

    /// Download the current tunnel-client release for this computer, check it
    /// against the release's checksums and put it in place.
    pub async fn mcp_tunnel_install(&self) -> Result<()> {
        let _one = self.mcp.tunnel.installing.lock().await;
        let http = reqwest::Client::builder()
            .user_agent("slim-email")
            .https_only(true)
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(network)?;
        let release: Value = serde_json::from_slice(&fetch(&http, RELEASE).await?)?;
        let tag = release["tag_name"].as_str().unwrap_or("").to_string();
        let name = asset_name(&tag, std::env::consts::OS, std::env::consts::ARCH)
            .ok_or_else(|| CoreError::Other("There is no tunnel-client for this system.".into()))?;
        let sums = fetch(&http, &asset_url(&release, SUMS)?).await?;
        let archive = fetch(&http, &asset_url(&release, &name)?).await?;

        let mut session = self.mcp.tunnel.session.lock().await;
        let dir = self.tunnel_files().dir;
        // Check and unpack first; the running one is only stopped for a good
        // copy (Windows cannot replace a running program).
        let staged = tokio::task::spawn_blocking(move || {
            let sums = String::from_utf8_lossy(&sums);
            stage(&dir, &name, &tag, &sums, &archive)
        })
        .await
        .map_err(|e| CoreError::Other(e.to_string()))??;
        self.tunnel_stop(&mut session).await;
        let replaced = replace_bin(&self.tunnel_files().bin(), &staged).await;
        // Either way there is a complete copy in place: run it.
        self.tunnel_start(&mut session).await?;
        replaced
    }
}

/// Put `staged` where `bin` is. The old copy only goes once the new one is in
/// place, and comes back if that fails. Windows may hold on to a program for a
/// moment after it has ended, hence the retries.
async fn replace_bin(bin: &Path, staged: &Path) -> Result<()> {
    let old = bin.with_extension("old");
    let _ = tokio::fs::remove_dir_all(&old).await;
    if bin.exists() {
        rename_patiently(bin, &old).await?;
    }
    if let Err(e) = rename_patiently(staged, bin).await {
        let _ = tokio::fs::rename(&old, bin).await;
        return Err(e.into());
    }
    let _ = tokio::fs::remove_dir_all(&old).await;
    Ok(())
}

async fn rename_patiently(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match tokio::fs::rename(from, to).await {
            Err(_) if tries < 10 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            done => return done,
        }
    }
}

/// Finish what a crash in the middle of [`replace_bin`] left undone.
async fn recover_bin(bin: &Path) {
    let old = bin.with_extension("old");
    if !bin.exists() && old.exists() {
        let _ = tokio::fs::rename(&old, bin).await;
    }
}

fn network(e: reqwest::Error) -> CoreError {
    CoreError::Network(e.to_string())
}

async fn fetch(http: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let mut response = http
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(network)?;
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        out.extend_from_slice(&chunk);
        if out.len() > MAX_DOWNLOAD {
            return Err(CoreError::Network("the download is too large".into()));
        }
    }
    Ok(out)
}

/// The release file for a system, in Rust's names for it.
fn asset_name(tag: &str, os: &str, arch: &str) -> Option<String> {
    let os = match os {
        "windows" => "windows",
        "macos" => "darwin",
        "linux" => "linux",
        _ => return None,
    };
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => return None,
    };
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'.' || b == b'-';
    (!tag.is_empty() && tag.bytes().all(plain))
        .then(|| format!("tunnel-client-{tag}-{os}-{arch}.zip"))
}

fn asset_url(release: &Value, name: &str) -> Result<String> {
    release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"] == name)
        .and_then(|a| a["browser_download_url"].as_str())
        .map(str::to_string)
        .ok_or_else(|| CoreError::Other(format!("The tunnel-client release has no {name}.")))
}

/// Check `archive` against the release's checksum list and unpack the program
/// into a new folder next to the final one. Only that one file is taken.
fn stage(dir: &Path, name: &str, tag: &str, sums: &str, archive: &[u8]) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let digest: String = Sha256::digest(archive)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let listed = sums.lines().any(|line| {
        let mut parts = line.split_whitespace();
        parts
            .next()
            .is_some_and(|sum| sum.eq_ignore_ascii_case(&digest))
            && parts.next().map(|n| n.trim_start_matches('*')) == Some(name)
    });
    if !listed {
        return Err(CoreError::Other(
            "The tunnel-client download doesn't match its published checksum, so it was not installed."
                .into(),
        ));
    }
    let broken = |e: zip::result::ZipError| CoreError::Other(format!("tunnel-client archive: {e}"));
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive)).map_err(broken)?;
    let mut program = zip.by_name(EXE).map_err(broken)?;
    let staged = dir.join("bin.new");
    if staged.exists() {
        std::fs::remove_dir_all(&staged)?;
    }
    std::fs::create_dir_all(&staged)?;
    let path = staged.join(EXE);
    std::io::copy(&mut program, &mut std::fs::File::create(&path)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::write(staged.join("VERSION"), tag)?;
    Ok(staged)
}

/// Keep the child running until told to stop.
async fn supervise(core: Core, config: Config, token: String, mut stop: oneshot::Receiver<()>) {
    let files = core.tunnel_files();
    child::kill_stale(&files.pid(), &files.exe()).await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_default();
    let live = &core.mcp.tunnel.live;
    let mut failures = 0usize;
    loop {
        let started = Instant::now();
        // What is in the log so far is about earlier runs.
        let log_start = std::fs::metadata(files.log()).map_or(0, |m| m.len());
        let launched = match core.credentials().load_async(0, Slot::McpTunnelKey).await {
            Ok(key) => launch(&files, &config, &key, &token)
                .map_err(|e| format!("tunnel-client could not start: {e}")),
            Err(e) => Err(format!("The OpenAI key could not be read: {e}")),
        };
        match launched {
            Ok(child) => {
                live.lock().unwrap().child = Some(child);
                let why = tokio::select! {
                    why = watch(&core, &files, &http, log_start) => why,
                    _ = &mut stop => {
                        // Taken out first: the lock is not held while waiting.
                        let child = live.lock().unwrap().child.take();
                        if let Some(mut running) = child {
                            let _ = running.child.kill().await;
                        }
                        let _ = tokio::fs::remove_file(files.pid()).await;
                        return;
                    }
                };
                let mut live = live.lock().unwrap();
                live.child = None;
                live.connected = false;
                live.restarts += 1;
                live.error = Some(why);
            }
            Err(e) => {
                live.lock().unwrap().error = Some(e);
            }
        }
        if core.mcp.tunnel.closing.load(Ordering::SeqCst) {
            return;
        }
        if started.elapsed() > STABLE {
            failures = 0;
        }
        let pause = BACKOFF[failures.min(BACKOFF.len() - 1)];
        failures += 1;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(pause)) => {}
            _ = &mut stop => return,
        }
    }
}

fn launch(files: &Files, config: &Config, key: &str, token: &str) -> std::io::Result<Confined> {
    std::fs::create_dir_all(&files.dir)?;
    if std::fs::metadata(files.log()).is_ok_and(|m| m.len() > MAX_LOG) {
        std::fs::remove_file(files.log())?;
    }
    // Left from the last run, it would point at a port someone else may own.
    let _ = std::fs::remove_file(files.health());
    let mut command = tokio::process::Command::new(files.exe());
    command
        .arg("run")
        .args(["--control-plane.tunnel-id", &config.tunnel_id])
        .args(["--control-plane.api-key", &format!("env:{KEY_VAR}")])
        // A short first poll, so "connected" shows soon after a start.
        .args(["--control-plane.initial-poll-timeout", "1s"])
        .args([
            "--mcp.server-url",
            &format!("url={},channel=main", super::url_for(config.port)),
        ])
        .args([
            "--mcp.extra-headers",
            &format!("Authorization: env:{AUTH_VAR}"),
        ])
        .args(["--mcp.oauth-discovery", "disabled"])
        .args(["--health.listen-addr", "127.0.0.1:0"])
        .arg("--health.url-file")
        .arg(files.health())
        .arg("--pid.file")
        .arg(files.pid())
        .arg("--log.file")
        .arg(files.log())
        .args(["--log.format", "json", "--log.level", "warn"])
        .env(KEY_VAR, key)
        .env(AUTH_VAR, format!("Bearer {token}"))
        // Another tunnel's configuration on this computer is not ours.
        .env_remove("TUNNEL_CLIENT_CONFIG")
        .env_remove("TUNNEL_CLIENT_PROFILE")
        .env_remove("TUNNEL_CLIENT_PROFILE_FILE")
        .env_remove("LOG_HTTP_RAW_UNSAFE")
        .current_dir(&files.dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    child::spawn(command)
}

/// Follow a running child: note whether it reaches OpenAI, and return why once
/// it has ended.
async fn watch(core: &Core, files: &Files, http: &reqwest::Client, log_start: u64) -> String {
    let live = &core.mcp.tunnel.live;
    let mut next_check = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let ended = match &mut live.lock().unwrap().child {
            Some(running) => running.child.try_wait(),
            None => return "tunnel-client stopped".into(),
        };
        match ended {
            Ok(None) => {}
            Ok(Some(status)) => {
                return last_error(&files.log(), log_start)
                    .unwrap_or_else(|| format!("tunnel-client stopped ({status})"));
            }
            Err(e) => return format!("tunnel-client stopped ({e})"),
        }
        if Instant::now() < next_check {
            continue;
        }
        let link = check(files, http).await;
        let connected = link == Link::Up;
        next_check = Instant::now() + Duration::from_secs(if connected { 10 } else { 1 });
        let error = (link == Link::Down).then(|| {
            last_error(&files.log(), log_start).unwrap_or_else(|| "OpenAI can't be reached.".into())
        });
        let was_connected = {
            let mut live = live.lock().unwrap();
            if link != Link::Unknown {
                live.error = error;
            }
            std::mem::replace(&mut live.connected, connected)
        };
        if connected && !was_connected {
            core.mcp_nudge_wakes();
        }
    }
}

#[derive(Debug, PartialEq)]
enum Link {
    Unknown,
    Up,
    Down,
}

/// Ask the child about its connection to OpenAI. Its own "ready" is not
/// enough: it says so with a rejected key, too.
async fn check(files: &Files, http: &reqwest::Client) -> Link {
    let Ok(base) = std::fs::read_to_string(files.health()) else {
        return Link::Unknown;
    };
    let base = base.trim().trim_end_matches('/');
    if !base.starts_with("http://127.0.0.1:") {
        return Link::Unknown;
    }
    let Ok(response) = http.get(format!("{base}/health?details=true")).send().await else {
        return Link::Unknown;
    };
    let body = response.bytes().await.unwrap_or_default();
    link_state(&serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn link_state(health: &Value) -> Link {
    match health["components"]["control-plane"]["status"].as_str() {
        Some("ok") => Link::Up,
        Some("degraded" | "error" | "failed" | "down") => Link::Down,
        _ => Link::Unknown,
    }
}

/// The newest problem in the child's log after `start`, in its own words.
fn last_error(log: &Path, start: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(log).ok()?;
    let len = file.metadata().ok()?.len();
    // Shorter than before: it was started afresh.
    let start = if start > len { 0 } else { start };
    file.seek(SeekFrom::Start(start.max(len.saturating_sub(32 * 1024))))
        .ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    String::from_utf8_lossy(&tail)
        .lines()
        .rev()
        .find_map(|line| {
            let entry: Value = serde_json::from_str(line).ok()?;
            let text = entry["error_message"]
                .as_str()
                .or(entry["error"].as_str())?;
            Some(text.chars().take(300).collect())
        })
}

#[cfg(test)]
#[path = "tunnel_tests.rs"]
mod tests;
