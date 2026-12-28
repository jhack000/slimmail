//! MCP Events (<https://developers.openai.com/plugins/build/mcp-events>):
//! ChatGPT subscribes through its tunnel and is called back when mail arrives,
//! so a chat can act on new mail instead of polling for it.
//!
//! A callback says only where to look: the account, thread and message ids
//! this app made up, and when the mail arrived. Never a sender, a subject or
//! any text. ChatGPT then reads the message with `get_message`, under the
//! same permissions as any other tool call.
//!
//! Wakes are queued in the transaction that stores the message, under the same
//! test as a desktop notification, so a first sync, a catch-up at launch or a
//! mailbox reset wakes nobody. They are sent from an outbox that survives a
//! restart: signed (Standard Webhooks), to public https addresses only, with
//! no redirect followed, retried with growing pauses, and once per message.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Core;
use crate::accounts::credentials::Slot;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{Settings, now_ms};

/// The one event offered. A stable name: ChatGPT stores it.
pub(super) const EVENT: &str = "mail.new";

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;
/// How long a subscription lasts unless it is refreshed. The default is also
/// the maximum: this computer may be asleep when a refresh is due.
const TTL_MIN: i64 = 5 * MINUTE;
const TTL_MAX: i64 = 7 * DAY;
/// Pauses before each further attempt, in ms; then the wake is given up.
const RETRIES: [i64; 7] = [
    5_000,
    30_000,
    2 * MINUTE,
    10 * MINUTE,
    30 * MINUTE,
    60 * MINUTE,
    120 * MINUTE,
];
/// That a wake was accepted does not mean anyone acted on it. Unless it is
/// confirmed (see `mcp_confirm_wakes`) this long after each time it was
/// accepted, it is sent again, as the same event; after the last it is given up.
const CONFIRM: [i64; 3] = [15 * MINUTE, 60 * MINUTE, 240 * MINUTE];
/// A wake this old is no longer news.
const STALE: i64 = DAY;
/// Finished wakes are listed in Settings for this long.
const KEEP: i64 = 7 * DAY;
/// After a secret changes, callbacks are signed with the old one too.
const ROTATION: i64 = 60 * MINUTE;
/// How long an address that echoed our challenge stays trusted.
const VERIFIED: i64 = DAY;
const MAX_SUBSCRIPTIONS: i64 = 50;
/// Wakes one subscription gets per hour. A computer back from a long sleep can
/// find a hundred new messages; nobody needs a hundred calls about it.
const HOURLY: i64 = 60;
const MAX_REPLY: usize = 64 * 1024;

/// Why a callback did not get an answer.
#[derive(Debug)]
pub(super) enum PostError {
    /// Not an address we will ever call.
    Refused(String),
    Timeout,
    Unreachable(String),
}

/// Sends one callback. A trait so tests can stand in for ChatGPT, which
/// [`PublicHttps`] makes impossible on purpose (loopback is refused).
#[async_trait::async_trait]
pub(super) trait Callback: Send + Sync {
    async fn post(
        &self,
        url: &url::Url,
        headers: &[(&'static str, String)],
        body: Vec<u8>,
    ) -> std::result::Result<(u16, Vec<u8>), PostError>;
}

pub(super) struct WakeState {
    pub(super) callback: Mutex<Arc<dyn Callback>>,
    /// Callback URL -> when it last echoed a challenge.
    verified: Mutex<HashMap<String, i64>>,
    nudge: tokio::sync::Notify,
}

impl Default for WakeState {
    fn default() -> Self {
        WakeState {
            callback: Mutex::new(Arc::new(PublicHttps)),
            verified: Mutex::default(),
            nudge: tokio::sync::Notify::new(),
        }
    }
}

/// An `events/*` failure: JSON-RPC code, message and optional `data`.
#[derive(Debug)]
pub(super) struct RpcFailure {
    pub(super) code: i64,
    pub(super) message: String,
    pub(super) reason: Option<&'static str>,
}

fn invalid(message: impl Into<String>) -> RpcFailure {
    RpcFailure {
        code: -32602,
        message: message.into(),
        reason: None,
    }
}

fn callback_failed(reason: &'static str, message: impl Into<String>) -> RpcFailure {
    RpcFailure {
        code: -32015,
        message: message.into(),
        reason: Some(reason),
    }
}

impl From<CoreError> for RpcFailure {
    fn from(e: CoreError) -> Self {
        RpcFailure {
            code: -32603,
            message: e.to_string(),
            reason: None,
        }
    }
}

/// What a subscription follows. Serialized with defaults left out, so equal
/// requests always give equal text (the subscription id is made from it).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeArgs {
    /// Only mail to this account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<i64>,
    /// Skip newsletters, notifications and other automated mail.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub people_only: bool,
}

/// A subscription as Settings shows it. The callback URL is a capability, so
/// only its host leaves the core.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WakeSubscription {
    pub id: String,
    pub host: String,
    pub account_id: Option<i64>,
    pub people_only: bool,
    pub created_at: i64,
    pub expires_at: i64,
}

/// A recent wake as Settings shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WakeDelivery {
    pub at: i64,
    /// pending | sent | confirmed | unconfirmed | failed | dropped
    pub status: String,
    pub attempts: i64,
    pub result: Option<String>,
}

/// Whether the user lets ChatGPT be woken right now.
pub(super) fn switched_on(settings: &Settings) -> bool {
    settings.mcp_enabled && settings.mcp_tunnel_enabled && settings.mcp_tunnel_events
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// A message that just arrived.
pub(crate) struct Arrival {
    pub(crate) account_id: i64,
    pub(crate) thread_id: i64,
    pub(crate) message_id: i64,
    pub(crate) at: i64,
    /// Written by a person, as far as we can tell.
    pub(crate) personal: bool,
}

/// Queue a wake for every subscription `mail` matches, in the caller's
/// transaction. The caller has already established that it is new mail.
pub(crate) fn queue(conn: &Connection, settings: &Settings, mail: &Arrival) -> Result<()> {
    if !switched_on(settings) {
        return Ok(());
    }
    let now = now_ms();
    let mut stmt =
        conn.prepare_cached("SELECT id, args FROM mcp_event_subs WHERE expires_at > ?1")?;
    let subs = stmt
        .query_map([now], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (sub, args) in subs {
        let args: WakeArgs = serde_json::from_str(&args)?;
        if args.account_id.is_some_and(|id| id != mail.account_id)
            || (args.people_only && !mail.personal)
        {
            continue;
        }
        // The arrival time is part of the id because SQLite may give a deleted
        // message's row id to a later one; the subscription because each has to
        // confirm for itself.
        let who = sub.trim_start_matches("sub_");
        let who = who.get(..8).unwrap_or(who);
        let event_id = format!("evt_{}_{}_{who}", mail.message_id, mail.at);
        let body = json!({
            "eventId": event_id,
            "name": EVENT,
            "timestamp": iso(mail.at),
            "data": {
                "account_id": mail.account_id,
                "thread_id": mail.thread_id,
                "message_id": mail.message_id,
            },
            "cursor": null,
        });
        // Over the limit it is still listed in Settings, as skipped.
        conn.execute(
            "INSERT OR IGNORE INTO mcp_event_outbox
               (sub_id, event_id, message_id, body, next_at, created_at, status, result)
             SELECT ?1, ?2, ?3, ?4, ?5, ?5,
                    CASE WHEN n < ?6 THEN 'pending' ELSE 'dropped' END,
                    CASE WHEN n < ?6 THEN NULL ELSE 'too many in an hour' END
             FROM (SELECT COUNT(*) AS n FROM mcp_event_outbox
                   WHERE sub_id = ?1 AND created_at > ?7 AND status <> 'dropped')",
            params![
                sub,
                event_id,
                mail.message_id,
                body.to_string(),
                now,
                HOURLY,
                now - 60 * MINUTE
            ],
        )?;
    }
    Ok(())
}

// ---------- what ChatGPT calls ----------

fn definition() -> Value {
    json!({
        "name": EVENT,
        "description": "New mail arrived in the user's inbox. Says only which message: read it with \
            get_message(message_id) or get_thread(thread_id), here or, if those are not offered here, \
            over another connection to Slim Email. Then call confirm_wakeups with the eventId, or the same \
            event is sent again; if you already handled that eventId, only confirm it. Mail that was already there, sent mail \
            and mail read elsewhere first don't count. Optionally one account (see list_accounts), \
            or only mail written by people. After a flood (more than 60 in an hour) the rest is not \
            announced: list_threads shows it.",
        "delivery": ["webhook"],
        "inputSchema": {
            "type": "object",
            "properties": {
                "account_id": { "type": "integer", "description": "Only this account (see list_accounts). Omit for all." },
                "people_only": { "type": "boolean", "description": "Skip newsletters, notifications and other automated mail." },
            },
            "additionalProperties": false,
        },
        "payloadSchema": {
            "type": "object",
            "properties": {
                "account_id": { "type": "integer" },
                "thread_id": { "type": "integer" },
                "message_id": { "type": "integer" },
            },
            "required": ["account_id", "thread_id", "message_id"],
            "additionalProperties": false,
        },
    })
}

/// Answer an `events/*` request.
pub(super) async fn handle(
    core: &Core,
    method: &str,
    params: &Value,
) -> std::result::Result<Value, RpcFailure> {
    if !switched_on(&core.get_settings().await?) {
        return Err(RpcFailure {
            code: -32001,
            message: "new-mail wake-ups are turned off in Slim Email Settings > AI clients (MCP)"
                .into(),
            reason: None,
        });
    }
    match method {
        "events/list" => Ok(json!({ "events": [definition()] })),
        "events/subscribe" => subscribe(core, params).await,
        "events/unsubscribe" => unsubscribe(core, params).await,
        _ => Err(RpcFailure {
            code: -32601,
            message: format!("method not found: {method}"),
            reason: None,
        }),
    }
}

fn parse_args(params: &Value) -> std::result::Result<WakeArgs, RpcFailure> {
    let name = params["name"].as_str().unwrap_or("");
    if name != EVENT {
        return Err(invalid(format!(
            "unknown event {name:?}: this server has {EVENT}"
        )));
    }
    match &params["arguments"] {
        Value::Null => Ok(WakeArgs::default()),
        args => serde_json::from_value(args.clone()).map_err(|e| invalid(e.to_string())),
    }
}

fn parse_callback(raw: &Value) -> std::result::Result<url::Url, RpcFailure> {
    let raw = raw.as_str().filter(|s| s.len() <= 2048).unwrap_or("");
    let url =
        url::Url::parse(raw).map_err(|_| invalid("delivery.url must be an absolute https URL"))?;
    if url.scheme() != "https" || url.host_str().is_none_or(str::is_empty) {
        return Err(invalid("delivery.url must be an absolute https URL"));
    }
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(invalid(
            "delivery.url must not hold credentials or a fragment",
        ));
    }
    Ok(url)
}

/// The HMAC key inside a `whsec_` secret.
fn signing_key(secret: &str) -> Option<Vec<u8>> {
    let key = BASE64.decode(secret.strip_prefix("whsec_")?).ok()?;
    (24..=64).contains(&key.len()).then_some(key)
}

/// Standard Webhooks: `v1,<base64 HMAC-SHA256 of id.seconds.body>` for each
/// secret, separated by spaces.
fn sign(secrets: &[&str], id: &str, seconds: i64, body: &[u8]) -> String {
    let mut signed = format!("{id}.{seconds}.").into_bytes();
    signed.extend_from_slice(body);
    secrets
        .iter()
        .filter_map(|s| signing_key(s))
        .map(|key| {
            let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &key);
            format!("v1,{}", BASE64.encode(ring::hmac::sign(&key, &signed)))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn headers(id: &str, sub: &str, secrets: &[&str], body: &[u8]) -> [(&'static str, String); 5] {
    let seconds = now_ms() / 1000;
    [
        ("content-type", "application/json".into()),
        ("webhook-id", id.into()),
        ("webhook-timestamp", seconds.to_string()),
        ("webhook-signature", sign(secrets, id, seconds, body)),
        ("x-mcp-subscription-id", sub.into()),
    ]
}

fn subscription_id(url: &url::Url, args: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(json!([url.as_str(), EVENT, args]).to_string().as_bytes());
    let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("sub_{hex}")
}

/// The keyring entry of one subscription.
#[derive(Clone, Serialize, Deserialize)]
struct Secrets {
    current: String,
    /// The one before, and until when it is still signed with.
    previous: Option<(String, i64)>,
}

async fn load_secrets(core: &Core, sub: &str) -> Result<Secrets> {
    let stored = core
        .credentials()
        .load_async(0, Slot::McpEventSecret(sub.into()))
        .await?;
    Ok(serde_json::from_str(&stored)?)
}

async fn subscribe(core: &Core, params: &Value) -> std::result::Result<Value, RpcFailure> {
    let args = parse_args(params)?;
    let delivery = &params["delivery"];
    if delivery["mode"].as_str().unwrap_or("webhook") != "webhook" {
        return Err(invalid("only webhook delivery is supported"));
    }
    let url = parse_callback(&delivery["url"])?;
    let secret = delivery["secret"].as_str().unwrap_or("").to_string();
    if signing_key(&secret).is_none() {
        return Err(invalid(
            "delivery.secret must be whsec_ followed by base64 of 24 to 64 bytes",
        ));
    }
    let args_json = serde_json::to_string(&args).map_err(CoreError::from)?;
    let id = subscription_id(&url, &args_json);

    let (sub, account) = (id.clone(), args.account_id);
    let (exists, full, known_account) = core
        .db
        .read(move |conn| {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM mcp_event_subs WHERE id = ?1)",
                [&sub],
                |r| r.get(0),
            )?;
            let active: i64 = conn.query_row(
                "SELECT COUNT(*) FROM mcp_event_subs WHERE expires_at > ?1",
                [now_ms()],
                |r| r.get(0),
            )?;
            let known: bool = match account {
                Some(id) => conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM accounts WHERE id = ?1)",
                    [id],
                    |r| r.get(0),
                )?,
                None => true,
            };
            Ok((exists, active >= MAX_SUBSCRIPTIONS, known))
        })
        .await?;
    if !known_account {
        return Err(invalid("no such account_id: see list_accounts"));
    }
    if full && !exists {
        return Err(invalid("too many subscriptions: end one first"));
    }

    verify(core, &id, &url, &secret).await?;

    let now = now_ms();
    let ttl = params["ttlMs"]
        .as_f64()
        .map_or(TTL_MAX, |ms| (ms as i64).clamp(TTL_MIN, TTL_MAX));
    let previous = match load_secrets(core, &id).await {
        Ok(old) if exists && old.current != secret => Some((old.current, now + ROTATION)),
        Ok(old) if exists => old.previous.filter(|(_, until)| *until > now),
        _ => None,
    };
    let entry = Secrets {
        current: secret,
        previous,
    };
    let entry = serde_json::to_string(&entry).map_err(CoreError::from)?;
    core.credentials()
        .store_async(0, Slot::McpEventSecret(id.clone()), entry)
        .await?;
    let (sub, target) = (id.clone(), url.to_string());
    core.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO mcp_event_subs (id, event, args, url, expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET expires_at = excluded.expires_at",
                params![sub, EVENT, args_json, target, now + ttl, now],
            )?;
            Ok(())
        })
        .await?;
    Ok(json!({
        "id": id,
        "refreshBefore": iso(now + ttl),
        "cursor": null,
        "truncated": false,
    }))
}

async fn unsubscribe(core: &Core, params: &Value) -> std::result::Result<Value, RpcFailure> {
    let args = parse_args(params)?;
    let url = parse_callback(&params["delivery"]["url"])?;
    let args = serde_json::to_string(&args).map_err(CoreError::from)?;
    core.mcp_end_wake(subscription_id(&url, &args)).await?;
    Ok(json!({}))
}

/// Before an address is told anything, it has to prove it expects us: it gets
/// a signed one-time value and must send it back.
async fn verify(
    core: &Core,
    sub: &str,
    url: &url::Url,
    secret: &str,
) -> std::result::Result<(), RpcFailure> {
    let known = core
        .mcp
        .wake
        .verified
        .lock()
        .unwrap()
        .get(url.as_str())
        .copied();
    if known.is_some_and(|at| now_ms() - at < VERIFIED) {
        return Ok(());
    }
    let challenge = super::new_token();
    let id = format!("msg_verification_{}", super::new_token());
    let body = json!({ "type": "verification", "challenge": challenge })
        .to_string()
        .into_bytes();
    let headers = headers(&id, sub, &[secret], &body);
    let callback = core.mcp.wake.callback.lock().unwrap().clone();
    let (status, reply) = callback
        .post(url, &headers, body)
        .await
        .map_err(|e| match e {
            PostError::Refused(why) => callback_failed("invalid_callback", why),
            PostError::Timeout => callback_failed("timeout", "the callback timed out"),
            PostError::Unreachable(why) => callback_failed("unreachable", why),
        })?;
    let reply: Value = serde_json::from_slice(&reply).unwrap_or(Value::Null);
    let echoed = reply["challenge"].as_str().unwrap_or("");
    if !(200..300).contains(&status) || !super::token_eq(echoed, &challenge) {
        return Err(callback_failed(
            "challenge_failed",
            format!("the callback did not echo the challenge (HTTP {status})"),
        ));
    }
    let mut verified = core.mcp.wake.verified.lock().unwrap();
    verified.retain(|_, at| now_ms() - *at < VERIFIED);
    verified.insert(url.to_string(), now_ms());
    Ok(())
}

// ---------- sending ----------

struct Due {
    sub: String,
    event_id: String,
    message_id: i64,
    body: String,
    retries: usize,
    accepted: usize,
    created_at: i64,
}

/// What became of one attempt.
enum Outcome {
    Sent(String),
    Failed(String),
    Dropped(&'static str),
    /// Settled some other way since it was picked up.
    Settled,
    Retry(String),
    /// The receiver says the subscription is over.
    Gone,
}

/// Send queued wakes for as long as the app runs.
pub(crate) async fn run(core: Core) {
    use tokio::sync::broadcast::error::RecvError;
    let mut bus = core.bus.subscribe();
    loop {
        let pause = deliver_due(&core).await.unwrap_or_else(|e| {
            tracing::warn!("mcp events: {e}");
            Duration::from_secs(60)
        });
        let until = tokio::time::Instant::now() + pause;
        loop {
            tokio::select! {
                event = bus.recv() => match event {
                    // Sync announces stored mail this way.
                    Ok(CoreEvent::MailUpdated { .. }) | Err(RecvError::Lagged(_)) => break,
                    Ok(_) => {}
                    Err(RecvError::Closed) => return,
                },
                _ = core.mcp.wake.nudge.notified() => break,
                _ = tokio::time::sleep_until(until) => break,
            }
        }
    }
}

/// Send everything that is due and say how long until the next one is.
async fn deliver_due(core: &Core) -> Result<Duration> {
    let now = now_ms();
    // Forget finished wakes and lapsed subscriptions first. With wake-ups
    // turned off, nothing queued may go out later by surprise.
    let (due, lapsed) = core
        .db
        .write(move |conn| {
            conn.execute(
                "DELETE FROM mcp_event_outbox
                 WHERE status NOT IN ('pending', 'sent') AND created_at < ?1",
                [now - KEEP],
            )?;
            if !switched_on(&repo::settings::get(conn)?) {
                conn.execute(
                    "UPDATE mcp_event_outbox SET result = 'turned off',
                            status = CASE WHEN accepted > 0 THEN 'unconfirmed' ELSE 'dropped' END
                     WHERE status IN ('pending', 'sent')",
                    [],
                )?;
            }
            let lapsed = conn
                .prepare_cached("SELECT id FROM mcp_event_subs WHERE expires_at < ?1")?
                .query_map([now - DAY], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            // One each, so a receiver that hangs holds up nobody else for long.
            let due = conn
                .prepare_cached(
                    "SELECT sub_id, event_id, message_id, body, retries, accepted, created_at,
                            MIN(next_at * 1000000 + message_id % 1000000)
                     FROM mcp_event_outbox
                     WHERE status IN ('pending', 'sent') AND next_at <= ?1 GROUP BY sub_id",
                )?
                .query_map([now], |r| {
                    Ok(Due {
                        sub: r.get(0)?,
                        event_id: r.get(1)?,
                        message_id: r.get(2)?,
                        body: r.get(3)?,
                        retries: r.get::<_, i64>(4)? as usize,
                        accepted: r.get::<_, i64>(5)? as usize,
                        created_at: r.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((due, lapsed))
        })
        .await?;
    for id in lapsed {
        core.mcp_end_wake(id).await?;
    }
    // Woken while the tunnel is down, ChatGPT could not read the mail and
    // would not come back for it. They wait; the tunnel nudges us when it is up.
    if !core.mcp.tunnel.connected() {
        return Ok(Duration::from_secs(3600));
    }
    for wake in due {
        let outcome = attempt(core, &wake).await?;
        finish(core, wake, outcome).await?;
    }
    let next: Option<i64> = core
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT MIN(next_at) FROM mcp_event_outbox WHERE status IN ('pending', 'sent')",
                [],
                |r| r.get(0),
            )?)
        })
        .await?;
    let pause = next.map_or(60 * MINUTE, |at| (at - now_ms()).clamp(0, 60 * MINUTE));
    Ok(Duration::from_millis(pause as u64))
}

async fn attempt(core: &Core, wake: &Due) -> Result<Outcome> {
    let now = now_ms();
    // Things may have changed while the one before was being sent.
    let (sub, event_id) = (wake.sub.clone(), wake.event_id.clone());
    let current: Option<(String, i64)> = core
        .db
        .read(move |conn| {
            if !switched_on(&repo::settings::get(conn)?) {
                return Ok(None);
            }
            Ok(conn
                .query_row(
                    "SELECT s.url, s.expires_at
                     FROM mcp_event_outbox o JOIN mcp_event_subs s ON s.id = o.sub_id
                     WHERE o.sub_id = ?1 AND o.event_id = ?2
                       AND o.status IN ('pending', 'sent')",
                    [sub, event_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?)
        })
        .await?;
    let Some((url, expires_at)) = current else {
        return Ok(Outcome::Settled);
    };
    if wake.accepted >= CONFIRM.len() {
        return Ok(Outcome::Dropped("no confirmation"));
    }
    if expires_at <= now {
        return Ok(Outcome::Dropped("subscription expired"));
    }
    if now - wake.created_at > STALE {
        return Ok(Outcome::Dropped("too old"));
    }
    // Deleted, or moved to the Bin or Spam since: nothing left to look at.
    let message_id = wake.message_id;
    let gone = core
        .db
        .read(move |conn| {
            let found: Option<i64> = conn
                .query_row("SELECT id FROM messages WHERE id = ?1", [message_id], |r| {
                    r.get(0)
                })
                .optional()?;
            Ok(found.is_none() || repo::folders::message_in_skipped_folder(conn, message_id)?)
        })
        .await?;
    if gone {
        return Ok(Outcome::Dropped("the message is gone"));
    }
    let Ok(url) = url::Url::parse(&url) else {
        return Ok(Outcome::Failed("bad callback URL".into()));
    };
    let secrets = match load_secrets(core, &wake.sub).await {
        Ok(secrets) => secrets,
        Err(e) => return Ok(Outcome::Retry(format!("signing secret: {e}"))),
    };
    let mut keys = vec![secrets.current.as_str()];
    if let Some((old, until)) = &secrets.previous
        && *until > now
    {
        keys.push(old);
    }
    let body = wake.body.clone().into_bytes();
    let headers = headers(&wake.event_id, &wake.sub, &keys, &body);
    let callback = core.mcp.wake.callback.lock().unwrap().clone();
    Ok(match callback.post(&url, &headers, body).await {
        Ok((status, _)) => {
            let result = format!("HTTP {status}");
            match status {
                200..=299 => Outcome::Sent(result),
                410 => Outcome::Gone,
                408 | 429 => Outcome::Retry(result),
                // A redirect is never followed, so asking again changes nothing.
                300..=499 => Outcome::Failed(result),
                _ => Outcome::Retry(result),
            }
        }
        Err(PostError::Refused(why)) => Outcome::Failed(why),
        Err(PostError::Timeout) => Outcome::Retry("timed out".into()),
        Err(PostError::Unreachable(why)) => Outcome::Retry(why),
    })
}

async fn finish(core: &Core, wake: Due, outcome: Outcome) -> Result<()> {
    let mut accepted = wake.accepted;
    let mut retries = 0;
    let (status, result, next_at) = match outcome {
        Outcome::Gone => return core.mcp_end_wake(wake.sub).await,
        Outcome::Settled => return Ok(()),
        Outcome::Sent(result) => {
            let wait = CONFIRM[accepted.min(CONFIRM.len() - 1)];
            accepted += 1;
            ("sent", result, now_ms() + wait)
        }
        Outcome::Failed(result) => ("failed", result, 0),
        // It did get there, so this is about what never came back.
        Outcome::Dropped(why) if accepted > 0 => ("unconfirmed", why.to_string(), 0),
        Outcome::Dropped(why) => ("dropped", why.to_string(), 0),
        Outcome::Retry(why) => match RETRIES.get(wake.retries) {
            Some(pause) => {
                retries = wake.retries + 1;
                ("pending", why, now_ms() + pause)
            }
            None => ("failed", why, 0),
        },
    };
    if status == "failed" {
        tracing::warn!("mcp events: a new-mail wake was not delivered: {result}");
    }
    let posted = !matches!(status, "dropped" | "unconfirmed") as i64;
    core.db
        .write(move |conn| {
            // Unless it was confirmed while we were still waiting for the answer.
            conn.execute(
                "UPDATE mcp_event_outbox
                 SET status = ?1, result = ?2, next_at = ?3, attempts = attempts + ?4,
                     retries = ?5, accepted = ?6
                 WHERE sub_id = ?7 AND event_id = ?8 AND status IN ('pending', 'sent')",
                params![
                    status,
                    result,
                    next_at,
                    posted,
                    retries as i64,
                    accepted as i64,
                    wake.sub,
                    wake.event_id
                ],
            )?;
            // The others would run into the same trouble: they wait with it.
            if status == "pending" {
                conn.execute(
                    "UPDATE mcp_event_outbox SET next_at = MAX(next_at, ?1)
                     WHERE sub_id = ?2 AND status IN ('pending', 'sent')",
                    params![next_at, wake.sub],
                )?;
            }
            Ok(())
        })
        .await
}

impl Core {
    /// End a subscription and forget its queued wakes and its secret. Fine if
    /// it is already gone.
    pub async fn mcp_end_wake(&self, id: String) -> Result<()> {
        let sub = id.clone();
        self.db
            .write(move |conn| Ok(conn.execute("DELETE FROM mcp_event_subs WHERE id = ?1", [sub])?))
            .await?;
        // Whether or not there was a row: an earlier try may have got no
        // further than that.
        self.credentials()
            .delete_async(0, Slot::McpEventSecret(id))
            .await
    }

    /// The woken chat says it is done with `events`, or, with `error`, that it
    /// could not deal with them. Either way they are not sent again. Answers
    /// with what is still open, so that one chat can catch up on missed wakes.
    pub(super) async fn mcp_confirm_wakes(
        &self,
        events: Vec<String>,
        error: Option<String>,
    ) -> Result<Value> {
        self.db
            .write(move |conn| {
                let (status, result) = match &error {
                    None => ("confirmed", None),
                    Some(why) => (
                        "failed",
                        Some(format!(
                            "ChatGPT: {}",
                            why.chars().take(200).collect::<String>()
                        )),
                    ),
                };
                let (mut confirmed, mut already, mut unknown) = (vec![], vec![], vec![]);
                for id in events {
                    let changed = conn.execute(
                        "UPDATE mcp_event_outbox SET status = ?1, result = ?2, next_at = 0
                         WHERE event_id = ?3 AND status NOT IN ('confirmed', ?1)",
                        params![status, result, id],
                    )?;
                    let exists: bool = conn.query_row(
                        "SELECT EXISTS (SELECT 1 FROM mcp_event_outbox WHERE event_id = ?1)",
                        [&id],
                        |r| r.get(0),
                    )?;
                    match (changed > 0, exists) {
                        (true, _) => confirmed.push(id),
                        (_, true) => already.push(id),
                        _ => unknown.push(id),
                    }
                }
                let open = conn
                    .prepare_cached(
                        "SELECT body FROM mcp_event_outbox WHERE status IN ('sent', 'unconfirmed')
                         ORDER BY created_at LIMIT 50",
                    )?
                    .query_map([], |r| r.get::<_, String>(0))?
                    .map(|body| {
                        let body: Value = serde_json::from_str(&body?)?;
                        Ok(json!({
                            "eventId": body["eventId"],
                            "timestamp": body["timestamp"],
                            "data": body["data"],
                        }))
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(json!({
                    "recorded": confirmed,
                    "already_settled": already,
                    "unknown": unknown,
                    "unconfirmed": open,
                }))
            })
            .await
    }

    /// Look at the outbox now: a setting that decides about it has changed.
    pub(super) fn mcp_nudge_wakes(&self) {
        self.mcp.wake.nudge.notify_one();
    }

    pub(super) async fn mcp_wake_report(
        &self,
    ) -> Result<(Vec<WakeSubscription>, Vec<WakeDelivery>)> {
        self.db
            .read(|conn| {
                let subs = conn
                    .prepare_cached(
                        "SELECT id, args, url, created_at, expires_at FROM mcp_event_subs
                         WHERE expires_at > ?1 ORDER BY created_at DESC",
                    )?
                    .query_map([now_ms()], |r| {
                        let args: String = r.get(1)?;
                        let args: WakeArgs = serde_json::from_str(&args).unwrap_or_default();
                        let url: String = r.get(2)?;
                        let host = url::Url::parse(&url)
                            .ok()
                            .and_then(|u| u.host_str().map(str::to_string));
                        Ok(WakeSubscription {
                            id: r.get(0)?,
                            host: host.unwrap_or_default(),
                            account_id: args.account_id,
                            people_only: args.people_only,
                            created_at: r.get(3)?,
                            expires_at: r.get(4)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let recent = conn
                    .prepare_cached(
                        "SELECT created_at, status, attempts, result FROM mcp_event_outbox
                         ORDER BY created_at DESC, rowid DESC LIMIT 10",
                    )?
                    .query_map([], |r| {
                        Ok(WakeDelivery {
                            at: r.get(0)?,
                            status: r.get(1)?,
                            attempts: r.get(2)?,
                            result: r.get(3)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((subs, recent))
            })
            .await
    }
}

// ---------- the network ----------

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b)) // carrier-grade NAT
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19))) // benchmarking
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let [a, b, ..] = ip.segments();
    // Global unicast, minus Teredo and other special blocks, documentation and
    // 6to4 (which wraps any IPv4 address).
    (a & 0xe000) == 0x2000 && !(a == 0x2001 && (b < 0x200 || b == 0xdb8)) && a != 0x2002
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

/// The real thing. The name is resolved once, every address must be public,
/// and the connection goes to those addresses, so a name that changes its
/// answer cannot lead us into the local network.
struct PublicHttps;

#[async_trait::async_trait]
impl Callback for PublicHttps {
    async fn post(
        &self,
        url: &url::Url,
        headers: &[(&'static str, String)],
        body: Vec<u8>,
    ) -> std::result::Result<(u16, Vec<u8>), PostError> {
        let host = url.host_str().unwrap_or("").to_string();
        // An IPv6 host is bracketed in a URL, not in a lookup.
        let name = host.trim_start_matches('[').trim_end_matches(']');
        let port = url.port_or_known_default().unwrap_or(443);
        let addrs: Vec<SocketAddr> = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::lookup_host((name, port)),
        )
        .await
        .map_err(|_| PostError::Timeout)?
        .map_err(|_| PostError::Unreachable(format!("cannot look up {host}")))?
        .collect();
        if addrs.is_empty() {
            return Err(PostError::Unreachable(format!("{host} has no address")));
        }
        if !addrs.iter().all(|a| is_public(a.ip())) {
            return Err(PostError::Refused(format!(
                "{host} is not a public address"
            )));
        }
        let failed = |e: reqwest::Error| {
            if e.is_timeout() {
                PostError::Timeout
            } else {
                // Without the URL: it is a secret of the subscriber's.
                PostError::Unreachable(e.without_url().to_string())
            }
        };
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .resolve_to_addrs(&host, &addrs)
            .build()
            .map_err(failed)?;
        let mut request = client.post(url.as_str()).body(body);
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let mut response = request.send().await.map_err(failed)?;
        let status = response.status().as_u16();
        let mut reply = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            reply.extend_from_slice(&chunk);
            if reply.len() > MAX_REPLY {
                break;
            }
        }
        Ok((status, reply))
    }
}

#[cfg(test)]
#[path = "wake_tests.rs"]
mod tests;
