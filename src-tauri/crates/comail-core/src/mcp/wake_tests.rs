//! ChatGPT is played by [`Receiver`]; mail arrives the way sync stores it.

use super::super::support;
use super::*;
use crate::config::Paths;
use crate::imap::FetchedHeader;

const URL: &str = "https://chatgpt.example/callback/1";

struct Receiver {
    status: Mutex<u16>,
    echo: Mutex<bool>,
    got: Mutex<Vec<(HashMap<&'static str, String>, Value)>>,
}

impl Receiver {
    fn new() -> Arc<Self> {
        Arc::new(Receiver {
            status: Mutex::new(200),
            echo: Mutex::new(true),
            got: Mutex::default(),
        })
    }
    fn events(&self) -> Vec<(HashMap<&'static str, String>, Value)> {
        let got = self.got.lock().unwrap();
        let events = got.iter().filter(|(_, b)| b["type"] != "verification");
        events.cloned().collect()
    }
    fn challenges(&self) -> usize {
        let all = self.got.lock().unwrap().len();
        all - self.events().len()
    }
}

#[async_trait::async_trait]
impl Callback for Receiver {
    async fn post(
        &self,
        _url: &url::Url,
        headers: &[(&'static str, String)],
        body: Vec<u8>,
    ) -> std::result::Result<(u16, Vec<u8>), PostError> {
        // Whoever sends it, the signature must cover these exact bytes.
        let headers: HashMap<_, _> = headers.iter().cloned().collect();
        let mut signed = format!(
            "{}.{}.",
            headers["webhook-id"], headers["webhook-timestamp"]
        )
        .into_bytes();
        signed.extend_from_slice(&body);
        let first = headers["webhook-signature"].split(' ').next().unwrap();
        let tag = BASE64.decode(first.strip_prefix("v1,").unwrap()).unwrap();
        let valid = [secret(1), secret(2)].iter().any(|s| {
            let key = signing_key(s).unwrap();
            let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &key);
            ring::hmac::verify(&key, &signed, &tag).is_ok()
        });
        assert!(valid, "bad signature");
        let body: Value = serde_json::from_slice(&body).unwrap();
        self.got.lock().unwrap().push((headers, body.clone()));
        if body["type"] == "verification" {
            let reply = if *self.echo.lock().unwrap() {
                body["challenge"].clone()
            } else {
                json!("nope")
            };
            return Ok((200, json!({ "challenge": reply }).to_string().into_bytes()));
        }
        Ok((*self.status.lock().unwrap(), Vec::new()))
    }
}

fn secret(n: u8) -> String {
    format!("whsec_{}", BASE64.encode([n; 32]))
}

fn request(arguments: Value, secret: &str) -> Value {
    json!({
        "name": EVENT,
        "arguments": arguments,
        "delivery": { "mode": "webhook", "url": URL, "secret": secret },
    })
}

async fn world() -> (tempfile::TempDir, Core, Arc<Receiver>) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::start(Paths::for_tests(dir.path())).await.unwrap();
    core.db
        .write(|c| {
            c.execute_batch(
                "INSERT INTO accounts
                   (id,email,provider,auth_kind,username,imap_host,imap_port,smtp_host,smtp_port,created_at)
                   VALUES (1,'me@test.dev','imap','password','me','h',993,'h',465,0),
                          (2,'work@test.dev','imap','password','me','h',993,'h',465,0);
                 INSERT INTO folders (id,account_id,imap_name,role)
                   VALUES (1,1,'INBOX','inbox'), (2,2,'INBOX','inbox'), (3,1,'Trash','trash');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut settings = core.get_settings().await.unwrap();
    settings.mcp_enabled = true;
    settings.mcp_port = port;
    settings.mcp_tunnel_enabled = true;
    core.set_settings(settings).await.unwrap();
    let receiver = Receiver::new();
    *core.mcp.wake.callback.lock().unwrap() = receiver.clone();
    core.mcp.tunnel.pretend(true);
    (dir, core, receiver)
}

/// Mail `uid` lands in the inbox of `account`; `live_from` is the first UID
/// that counts as new (`None` while catching up).
async fn arrive(core: &Core, account: i64, uid: u32, from: &str, live_from: Option<u32>) {
    let (config, folder) = core
        .db
        .read(move |c| {
            let config = repo::accounts::list_configs(c)?
                .into_iter()
                .find(|a| a.id == account)
                .unwrap();
            Ok((config, repo::folders::get(c, account)?.unwrap()))
        })
        .await
        .unwrap();
    let header = FetchedHeader {
        uid,
        flags: Default::default(),
        gm_msgid: None,
        gm_thrid: None,
        internal_date_ms: Some(now_ms()),
        size: None,
        header_bytes: format!(
            "From: {from}\r\nSubject: Secret plans {uid}\r\nMessage-ID: <{account}-{uid}@x>\r\n\r\n"
        )
        .into_bytes(),
        has_attachments: false,
        mime_plan: None,
    };
    let ctx = core.sync_ctx();
    let (threads, _) =
        crate::sync::engine::store_headers(&ctx, &config, &folder, vec![header], live_from)
            .await
            .unwrap();
    core.bus.emit(CoreEvent::MailUpdated {
        thread_ids: threads,
    });
}

async fn statuses(core: &Core) -> Vec<String> {
    let recent = core.mcp_wake_report().await.unwrap().1;
    recent.into_iter().map(|d| d.status).collect()
}

/// Wait for the worker to have tried everything that is due.
async fn settle(core: &Core) {
    core.mcp_nudge_wakes();
    for _ in 0..200 {
        let due: i64 = core
            .db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM mcp_event_outbox WHERE status IN ('pending','sent') AND next_at <= ?1",
                    [now_ms()],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        if due == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the outbox never settled");
}

#[tokio::test]
async fn new_mail_wakes_once_with_ids_only() {
    if !support::in_test_process(new_mail_wakes_once_with_ids_only, false) {
        return;
    }
    let (_dir, core, chatgpt) = world().await;
    let listed = handle(&core, "events/list", &Value::Null).await.unwrap();
    assert_eq!(listed["events"][0]["name"], EVENT);
    let sub = handle(&core, "events/subscribe", &request(json!({}), &secret(1)))
        .await
        .unwrap();
    assert_eq!(chatgpt.challenges(), 1);

    // Catching up, or below the watermark: not new.
    arrive(&core, 1, 5, "Ann <ann@corp.dev>", None).await;
    arrive(&core, 1, 6, "Ann <ann@corp.dev>", Some(10)).await;
    settle(&core).await;
    assert!(chatgpt.events().is_empty());

    arrive(&core, 1, 11, "Ann <ann@corp.dev>", Some(10)).await;
    // The same UID seen again by a later pass.
    arrive(&core, 1, 11, "Ann <ann@corp.dev>", Some(10)).await;
    settle(&core).await;
    settle(&core).await;
    let events = chatgpt.events();
    assert_eq!(events.len(), 1);
    let (headers, body) = &events[0];
    let keys: Vec<&String> = body["data"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["account_id", "message_id", "thread_id"]);
    assert!(body["timestamp"].as_str().unwrap().ends_with('Z'));
    let text = body.to_string();
    assert!(!text.contains("ann") && !text.contains("Secret"), "{text}");
    assert_eq!(headers["webhook-id"], body["eventId"].as_str().unwrap());
    assert_eq!(
        headers["x-mcp-subscription-id"],
        sub["id"].as_str().unwrap()
    );
    // The id leads to the message: over the connection on this computer, and
    // over the tunnel only once that is allowed.
    use super::super::tools::{Caller, call_as};
    let args = json!({ "message_id": body["data"]["message_id"] });
    let read = async |caller| call_as(&core, caller, "get_message", args.clone()).await;
    let local = read(Caller::Mcp).await.unwrap();
    assert!(local.contains("Secret plans 11"));
    let refused = read(Caller::Tunnel).await.unwrap_err();
    assert!(refused.contains("wake-ups only"), "{refused}");
    let mut settings = core.get_settings().await.unwrap();
    settings.mcp_tunnel_read = true;
    core.set_settings(settings).await.unwrap();
    let tunnel = read(Caller::Tunnel).await.unwrap();
    assert!(tunnel.contains("Secret plans 11"));
}

#[tokio::test]
async fn a_subscription_can_be_narrowed_refreshed_and_ended() {
    if !support::in_test_process(a_subscription_can_be_narrowed_refreshed_and_ended, false) {
        return;
    }
    let (_dir, core, chatgpt) = world().await;
    let narrow = json!({ "people_only": true, "account_id": 2 });
    let first = handle(
        &core,
        "events/subscribe",
        &request(narrow.clone(), &secret(1)),
    )
    .await
    .unwrap();
    arrive(&core, 1, 11, "Ann <ann@corp.dev>", Some(10)).await;
    arrive(&core, 2, 11, "noreply@shop.dev", Some(10)).await;
    arrive(&core, 2, 12, "Bo <bo@corp.dev>", Some(10)).await;
    settle(&core).await;
    assert_eq!(chatgpt.events().len(), 1);

    // A refresh with a new secret: same subscription, no new challenge, and
    // callbacks signed with both for a while.
    let again = handle(
        &core,
        "events/subscribe",
        &request(narrow.clone(), &secret(2)),
    )
    .await
    .unwrap();
    assert_eq!(first["id"], again["id"]);
    assert_eq!(chatgpt.challenges(), 1);
    arrive(&core, 2, 13, "Bo <bo@corp.dev>", Some(10)).await;
    settle(&core).await;
    let events = chatgpt.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].0["webhook-signature"].split(' ').count(), 2);

    for _ in 0..2 {
        let ended = handle(&core, "events/unsubscribe", &request(narrow.clone(), "")).await;
        assert_eq!(ended.unwrap(), json!({}));
    }
    arrive(&core, 2, 14, "Bo <bo@corp.dev>", Some(10)).await;
    settle(&core).await;
    assert_eq!(chatgpt.events().len(), 2);
    let id = first["id"].as_str().unwrap().to_string();
    assert!(load_secrets(&core, &id).await.is_err(), "secret kept");
}

#[tokio::test]
async fn failures_are_retried_and_a_gone_receiver_is_dropped() {
    if !support::in_test_process(failures_are_retried_and_a_gone_receiver_is_dropped, false) {
        return;
    }
    let (_dir, core, chatgpt) = world().await;
    handle(&core, "events/subscribe", &request(json!({}), &secret(1)))
        .await
        .unwrap();
    let make_due = async || {
        core.db
            .write(|c| Ok(c.execute("UPDATE mcp_event_outbox SET next_at = 0", [])?))
            .await
            .unwrap();
        settle(&core).await;
    };
    *chatgpt.status.lock().unwrap() = 503;
    arrive(&core, 1, 11, "Ann <ann@corp.dev>", Some(10)).await;
    settle(&core).await;
    assert_eq!(statuses(&core).await, ["pending"]);
    *chatgpt.status.lock().unwrap() = 200;
    make_due().await;
    assert_eq!(statuses(&core).await, ["sent"]);
    let events = chatgpt.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].1, events[1].1, "a retry is the same event");

    let done = events[0].1["eventId"].as_str().unwrap().to_string();
    core.mcp_confirm_wakes(vec![done], None).await.unwrap();

    // Binned before the retry: nothing left to announce.
    *chatgpt.status.lock().unwrap() = 503;
    arrive(&core, 1, 12, "Ann <ann@corp.dev>", Some(10)).await;
    settle(&core).await;
    core.db
        .write(|c| Ok(c.execute("UPDATE messages SET folder_id = 3 WHERE uid = 12", [])?))
        .await
        .unwrap();
    make_due().await;
    assert_eq!(statuses(&core).await[0], "dropped");

    *chatgpt.status.lock().unwrap() = 410;
    arrive(&core, 1, 13, "Ann <ann@corp.dev>", Some(10)).await;
    settle(&core).await;
    assert!(core.mcp_wake_report().await.unwrap().0.is_empty());
}

#[tokio::test]
async fn a_wake_nobody_confirms_is_sent_again_then_given_up() {
    if !support::in_test_process(a_wake_nobody_confirms_is_sent_again_then_given_up, false) {
        return;
    }
    use super::super::tools::{Caller, call_as};
    let (_dir, core, chatgpt) = world().await;
    handle(&core, "events/subscribe", &request(json!({}), &secret(1)))
        .await
        .unwrap();
    let make_due = async || {
        core.db
            .write(|c| Ok(c.execute("UPDATE mcp_event_outbox SET next_at = 0", [])?))
            .await
            .unwrap();
        settle(&core).await;
    };
    let confirm = async |args: Value| -> Value {
        let reply = call_as(&core, Caller::Tunnel, "confirm_wakeups", args).await;
        serde_json::from_str(&reply.unwrap()).unwrap()
    };
    let id = |n: usize| {
        chatgpt.events()[n].1["eventId"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // Accepted is not the end of it: due again, but not at once.
    arrive(&core, 1, 11, "Ann <ann@corp.dev>", Some(10)).await;
    settle(&core).await;
    assert_eq!(statuses(&core).await, ["sent"]);
    core.mcp_nudge_wakes();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(chatgpt.events().len(), 1);
    make_due().await;
    assert_eq!(chatgpt.events().len(), 2);
    assert_eq!(
        chatgpt.events()[0].1,
        chatgpt.events()[1].1,
        "the same event"
    );

    // Confirmed, once and for all. Ids nobody gave out are named as such.
    let first = id(0);
    let reply = confirm(json!({ "event_ids": [first, "evt_1_2_3"] })).await;
    assert_eq!(reply["recorded"], json!([first]));
    assert_eq!(reply["unknown"], json!(["evt_1_2_3"]));
    assert_eq!(reply["unconfirmed"], json!([]));
    let again = confirm(json!({ "event_ids": [first], "error": "late" })).await;
    assert_eq!(again["already_settled"], json!([first]));
    make_due().await;
    assert_eq!(chatgpt.events().len(), 2);
    assert_eq!(statuses(&core).await, ["confirmed"]);

    // Never confirmed: three times in all, then it says so. A chat that wakes
    // later is still told about it, by its ids alone, and can settle it.
    arrive(&core, 1, 12, "Ann <ann@corp.dev>", Some(10)).await;
    settle(&core).await;
    for _ in 0..4 {
        make_due().await;
    }
    assert_eq!(chatgpt.events().len(), 2 + CONFIRM.len());
    assert_eq!(statuses(&core).await[0], "unconfirmed");
    let open = confirm(json!({})).await;
    let missed = id(2);
    assert_eq!(open["unconfirmed"][0]["eventId"], json!(missed));
    assert!(!open.to_string().contains("ann"));
    confirm(json!({ "event_ids": [missed] })).await;
    assert_eq!(statuses(&core).await[0], "confirmed");

    // A reported problem ends it too, and shows.
    arrive(&core, 1, 13, "Ann <ann@corp.dev>", Some(10)).await;
    settle(&core).await;
    let third = id(chatgpt.events().len() - 1);
    confirm(json!({ "event_ids": [third], "error": "no local connection" })).await;
    let (_, recent) = core.mcp_wake_report().await.unwrap();
    assert_eq!(recent[0].status, "failed");
    assert!(
        recent[0]
            .result
            .as_ref()
            .unwrap()
            .contains("no local connection")
    );
}

#[tokio::test]
async fn wakes_wait_for_the_tunnel_and_a_flood_is_capped() {
    if !support::in_test_process(wakes_wait_for_the_tunnel_and_a_flood_is_capped, false) {
        return;
    }
    let (_dir, core, chatgpt) = world().await;
    handle(&core, "events/subscribe", &request(json!({}), &secret(1)))
        .await
        .unwrap();
    core.mcp.tunnel.pretend(false);
    for uid in 11..11 + HOURLY as u32 + 5 {
        arrive(&core, 1, uid, "Ann <ann@corp.dev>", Some(10)).await;
    }
    core.mcp_nudge_wakes();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        chatgpt.events().is_empty(),
        "sent while the tunnel was down"
    );
    core.mcp.tunnel.pretend(true);
    settle(&core).await;
    assert_eq!(chatgpt.events().len(), HOURLY as usize);
}

#[tokio::test]
async fn bad_requests_are_refused_and_the_switch_holds() {
    if !support::in_test_process(bad_requests_are_refused_and_the_switch_holds, false) {
        return;
    }
    let (_dir, core, chatgpt) = world().await;
    let good = request(json!({}), &secret(1));
    let with = |path: &str, value: Value| {
        let mut r = good.clone();
        *r.pointer_mut(path).unwrap() = value;
        r
    };
    for bad in [
        with("/name", json!("mail.deleted")),
        with("/arguments", json!({ "folder": "Trash" })),
        with("/arguments", json!({ "account_id": 99 })),
        with("/delivery/url", json!("http://chatgpt.example/x")),
        with("/delivery/url", json!("https://user:pw@chatgpt.example/x")),
        with("/delivery/secret", json!("plain")),
        with("/delivery/secret", json!("whsec_c2hvcnQ=")),
        with("/delivery/mode", json!("poll")),
    ] {
        let e = handle(&core, "events/subscribe", &bad).await.unwrap_err();
        assert_eq!(e.code, -32602, "{bad}");
    }
    assert_eq!(chatgpt.got.lock().unwrap().len(), 0, "nobody was called");

    *chatgpt.echo.lock().unwrap() = false;
    let e = handle(&core, "events/subscribe", &good).await.unwrap_err();
    assert_eq!((e.code, e.reason), (-32015, Some("challenge_failed")));
    *chatgpt.echo.lock().unwrap() = true;
    handle(&core, "events/subscribe", &good).await.unwrap();

    let mut settings = core.get_settings().await.unwrap();
    settings.mcp_tunnel_events = false;
    core.set_settings(settings).await.unwrap();
    assert!(handle(&core, "events/subscribe", &good).await.is_err());
    arrive(&core, 1, 11, "Ann <ann@corp.dev>", Some(10)).await;
    settle(&core).await;
    assert!(chatgpt.events().is_empty());
}

#[test]
fn only_public_addresses_are_called() {
    for ip in [
        "127.0.0.1",
        "10.0.0.5",
        "192.168.1.81",
        "172.16.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "224.0.0.1",
        "255.255.255.255",
        "::1",
        "::",
        "fd00::1",
        "fe80::1",
        "::ffff:192.168.1.1",
        "2002:c0a8:0101::1",
        "2001:db8::1",
        "64:ff9b::7f00:1",
    ] {
        assert!(!is_public(ip.parse().unwrap()), "{ip}");
    }
    for ip in ["8.8.8.8", "104.18.32.47", "2606:4700::6810:1"] {
        assert!(is_public(ip.parse().unwrap()), "{ip}");
    }
}

#[tokio::test]
async fn the_real_sender_refuses_this_computer() {
    for url in [
        "https://127.0.0.1/x",
        "https://localhost/x",
        "https://[::1]/x",
    ] {
        let url = url::Url::parse(url).unwrap();
        let sent = PublicHttps.post(&url, &[], Vec::new()).await;
        assert!(
            matches!(sent, Err(PostError::Refused(_))),
            "{url}: {sent:?}"
        );
    }
}

#[tokio::test]
async fn chatgpt_cannot_withdraw_a_scheduled_send() {
    use super::super::tools::{Caller, call_as};
    if !support::in_test_process(chatgpt_cannot_withdraw_a_scheduled_send, false) {
        return;
    }
    let (_dir, core, _chatgpt) = world().await;
    let mut settings = core.get_settings().await.unwrap();
    settings.mcp_tunnel_read = true;
    settings.mcp_tunnel_drafts = true;
    core.set_settings(settings).await.unwrap();
    let tool = |name, args| call_as(&core, Caller::Tunnel, name, args);
    let new = json!({ "to": ["ann@corp.dev"], "subject": "Hi", "body": "Hello", "account_id": 1 });
    let mut ids = Vec::new();
    for _ in 0..2 {
        assert!(tool("create_draft", new.clone()).await.is_ok());
        let known = ids.clone();
        let id: i64 = core
            .db
            .read(|c| {
                Ok(
                    c.query_row("SELECT MAX(id) FROM messages WHERE is_draft", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert!(!known.contains(&id));
        ids.push(id);
    }
    let (free, queued) = (ids[0], ids[1]);
    core.db
        .write(move |c| {
            c.execute(
                "INSERT INTO pending_actions (account_id, message_id, kind, payload, not_before, created_at)
                 VALUES (1, ?1, 'send', '{}', 9999999999999, 0)",
                [queued],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        tool("delete_draft", json!({ "draft_id": free }))
            .await
            .is_ok()
    );
    assert!(
        tool("delete_draft", json!({ "draft_id": queued }))
            .await
            .is_err()
    );
    let left: i64 = core
        .db
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM pending_actions WHERE kind = 'send' AND state = 'pending'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(left, 1);
}
