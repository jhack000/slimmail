use super::*;
use serde_json::json;

#[cfg(unix)]
use super::super::support;

fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn sum(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn a_download_is_installed_only_when_its_checksum_is_listed() {
    let dir = tempfile::tempdir().unwrap();
    let name = "tunnel-client-v1.2.3-linux-amd64.zip";
    let zip = archive(&[
        (EXE, b"program"),
        ("cloudflared", b"other"),
        ("../out", b"x"),
    ]);
    let good = format!("{}  other.zip\n{}  {name}\n", sum(b"x"), sum(&zip));
    let staged = stage(dir.path(), name, "v1.2.3", &good, &zip).unwrap();
    let mut files: Vec<_> = std::fs::read_dir(&staged)
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, ["VERSION", EXE]);
    assert_eq!(std::fs::read(staged.join(EXE)).unwrap(), b"program");

    // Another file's sum, or none at all.
    for sums in [format!("{}  other.zip", sum(&zip)), String::new()] {
        let dir = tempfile::tempdir().unwrap();
        assert!(stage(dir.path(), name, "v1.2.3", &sums, &zip).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn release_files_are_named_for_the_system() {
    let name = |os, arch| asset_name("v0.0.23", os, arch);
    assert_eq!(
        name("windows", "x86_64").unwrap(),
        "tunnel-client-v0.0.23-windows-amd64.zip"
    );
    assert_eq!(
        name("macos", "aarch64").unwrap(),
        "tunnel-client-v0.0.23-darwin-arm64.zip"
    );
    assert!(name("freebsd", "x86_64").is_none());
    assert!(asset_name("../v1", "linux", "x86_64").is_none());
}

#[test]
fn ids_and_keys_are_checked() {
    assert!(valid_id("tunnel_0123456789abcdef"));
    for bad in [
        "",
        "tunnel_",
        "0123456789abcdef",
        "tunnel_0123456 --x",
        "tunnel_01234567\n",
    ] {
        assert!(!valid_id(bad), "{bad:?}");
    }
    assert!(valid_key("sk-proj-0123456789abcdef"));
    assert!(!valid_key("sk-short"));
    assert!(!valid_key("sk-0123456789 0123456789"));
}

#[test]
fn a_rejected_key_is_not_connected() {
    // Shapes tunnel-client 0.0.23 answers with.
    let health = |status: &str| json!({ "ready": true, "components": { "control-plane": { "status": status } } });
    assert_eq!(link_state(&health("ok")), Link::Up);
    assert_eq!(link_state(&health("degraded")), Link::Down);
    assert_eq!(link_state(&health("unknown")), Link::Unknown);
    assert_eq!(link_state(&Value::Null), Link::Unknown);
    let log = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        log.path(),
        "{\"level\":\"WARN\",\"msg\":\"poll failed\",\"error\":\"long\",\"error_message\":\"Incorrect API key provided\"}\n{\"level\":\"WARN\",\"msg\":\"other\"}\nnot json\n",
    )
    .unwrap();
    assert_eq!(
        last_error(log.path(), 0).unwrap(),
        "Incorrect API key provided"
    );
    // Nothing since this run began.
    let len = std::fs::metadata(log.path()).unwrap().len();
    assert_eq!(last_error(log.path(), len), None);
}

#[tokio::test]
async fn an_update_replaces_the_program_or_leaves_it_alone() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    let new = dir.path().join("bin.new");
    let put = |dir: &Path, text: &str| {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(EXE), text).unwrap();
    };
    let installed = || std::fs::read_to_string(bin.join(EXE)).unwrap();
    put(&new, "one");
    replace_bin(&bin, &new).await.unwrap();
    put(&new, "two");
    replace_bin(&bin, &new).await.unwrap();
    assert_eq!(installed(), "two");
    // Nothing to put in its place.
    assert!(replace_bin(&bin, &new).await.is_err());
    assert_eq!(installed(), "two");
    // The app ended between the two steps.
    std::fs::rename(&bin, dir.path().join("bin.old")).unwrap();
    recover_bin(&bin).await;
    assert_eq!(installed(), "two");
}

#[cfg(unix)]
mod running {
    use super::*;
    use crate::config::Paths;
    use std::os::unix::fs::PermissionsExt;

    /// A tunnel-client that writes down how it was started and reports the
    /// health served at `health`.
    fn fake_client(files: &Files, health: &str) {
        std::fs::create_dir_all(files.bin()).unwrap();
        let script = format!(
            "#!/bin/sh\necho \"$@\" > args.txt\necho \"$SLIM_EMAIL_TUNNEL_KEY|$SLIM_EMAIL_TUNNEL_AUTH\" > env.txt\n\
             echo $$ >> pids.txt\necho {health} > health-url.txt\nexec sleep 60\n"
        );
        std::fs::write(files.exe(), script).unwrap();
        std::fs::set_permissions(files.exe(), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(files.bin().join("VERSION"), "v0.0.23").unwrap();
    }

    async fn state(core: &Core, wanted: &str) {
        for _ in 0..150 {
            if core.mcp_tunnel_status().await.unwrap().state == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{:?}", core.mcp_tunnel_status().await.unwrap());
    }

    fn alive(pid: &str) -> bool {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        !stat.is_empty() && !stat.contains(") Z")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_tunnel_runs_as_set_and_opens_only_mail_and_drafts() {
        if !support::in_test_process(the_tunnel_runs_as_set_and_opens_only_mail_and_drafts, false) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(dir.path())).await.unwrap();
        // Stands in for tunnel-client's own health endpoint.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let health = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/health",
            axum::routing::get(|| async {
                axum::Json(json!({ "components": { "control-plane": { "status": "ok" } } }))
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });

        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut settings = core.get_settings().await.unwrap();
        settings.mcp_enabled = true;
        settings.mcp_port = port;
        settings.mcp_tunnel_enabled = true;
        settings.mcp_tunnel_id = "tunnel_0123456789abcdef".into();
        // All of it allowed to apps on this computer.
        settings.mcp_allow_send = true;
        settings.mcp_allow_actions = true;
        settings.mcp_allow_settings = true;
        settings.mcp_allow_calendar = true;
        core.set_settings(settings.clone()).await.unwrap();
        assert_eq!(core.mcp_tunnel_status().await.unwrap().state, "setup");
        let files = core.tunnel_files();
        fake_client(&files, &health);
        core.mcp_tunnel_set_key("sk-test-0123456789abcdef".into())
            .await
            .unwrap();
        state(&core, "connected").await;

        let read = |name: &str| std::fs::read_to_string(files.dir.join(name)).unwrap();
        let args = read("args.txt");
        assert!(args.contains("--control-plane.tunnel-id tunnel_0123456789abcdef"));
        assert!(args.contains(&format!("url=http://127.0.0.1:{port}/mcp,channel=main")));
        let env = read("env.txt");
        let (key, auth) = env.trim().split_once('|').unwrap();
        assert_eq!(key, "sk-test-0123456789abcdef");
        let token = auth.strip_prefix("Bearer ").unwrap().to_string();
        assert!(!args.contains(key) && !args.contains(&token), "{args}");
        assert_ne!(token, core.mcp_token().await.unwrap());

        let http = reqwest::Client::new();
        let url = super::super::super::url_for(port);
        let rpc = async |token: &str, method: &str, params: Value| -> Value {
            let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
            let reply = http
                .post(&url)
                .bearer_auth(token)
                .header("origin", "https://chatgpt.com")
                .body(body.to_string())
                .send()
                .await
                .unwrap();
            serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap_or(Value::Null)
        };
        // Unless reading is turned on it is for wake-ups only: no tools, no
        // prompts, and not a word about the user.
        core.db
            .write(|c| {
                c.execute_batch(
                    "INSERT INTO accounts
                       (id,email,provider,auth_kind,username,imap_host,imap_port,smtp_host,smtp_port,created_at)
                       VALUES (1,'me@test.dev','imap','password','me','h',993,'h',465,0)",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        settings.mcp_instructions = "Call me Zed.".into();
        core.set_settings(settings.clone()).await.unwrap();
        let hello = rpc(&token, "initialize", json!({})).await;
        assert!(hello["result"]["capabilities"]["events"].is_object());
        let told = hello["result"]["instructions"].as_str().unwrap();
        assert!(told.contains("mail.new"));
        assert!(
            !told.contains("test.dev") && !told.contains("Zed"),
            "{told}"
        );
        let tools = rpc(&token, "tools/list", json!({})).await;
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(tools["result"]["tools"][0]["name"], "confirm_wakeups");
        let prompts = rpc(&token, "prompts/list", json!({})).await;
        assert_eq!(prompts["result"]["prompts"], json!([]));
        let events = rpc(&token, "events/list", json!({})).await;
        assert_eq!(events["result"]["events"][0]["name"], "mail.new");
        for def in super::super::super::tools::all_defs() {
            if def.name == "confirm_wakeups" {
                continue;
            }
            let reply = rpc(&token, "tools/call", json!({ "name": def.name })).await;
            assert_eq!(reply["result"]["isError"], true, "{}", def.name);
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("ChatGPT tunnel"), "{}: {text}", def.name);
        }

        settings.mcp_tunnel_read = true;
        settings.mcp_tunnel_drafts = true;
        core.set_settings(settings.clone()).await.unwrap();
        let hello = rpc(&token, "initialize", json!({})).await;
        assert!(
            hello["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("test.dev")
        );
        assert!(hello["result"]["capabilities"]["events"].is_object());
        let told = hello["result"]["instructions"].as_str().unwrap();
        assert!(told.contains("mail.new") && told.contains("; send: turned off"));
        let tools = rpc(&token, "tools/list", json!({})).await;
        let mut names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "attach_to_draft",
                "confirm_wakeups",
                "create_draft",
                "create_reply_draft",
                "delete_draft",
                "get_message",
                "get_thread",
                "inbox_brief",
                "list_accounts",
                "list_folders",
                "list_labels",
                "list_threads",
                "search_contacts",
                "search_emails",
                "unread_counts",
                "update_draft",
            ]
        );
        // Not listed is not enough: calling them is refused as well, although
        // apps on this computer may.
        for def in super::super::super::tools::all_defs() {
            if names.contains(&def.name) {
                continue;
            }
            let reply = rpc(&token, "tools/call", json!({ "name": def.name })).await;
            assert_eq!(reply["result"]["isError"], true, "{}", def.name);
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("ChatGPT tunnel"), "{}: {text}", def.name);
        }
        let events = rpc(&token, "events/list", json!({})).await;
        assert_eq!(events["result"]["events"][0]["name"], "mail.new");
        // The user's own token has no events, and still refuses other origins.
        let own = core.mcp_token().await.unwrap();
        assert!(rpc(&own, "events/list", json!({})).await.is_null());

        // It comes back when it stops by itself.
        let pid = read("pids.txt").trim().to_string();
        assert!(alive(&pid));
        std::process::Command::new("kill")
            .arg(&pid)
            .status()
            .unwrap();
        for _ in 0..100 {
            if read("pids.txt").lines().count() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        state(&core, "connected").await;
        let second = read("pids.txt").lines().last().unwrap().to_string();
        assert_ne!(pid, second);

        // Off means off, for the process and for its token.
        settings.mcp_tunnel_enabled = false;
        core.set_settings(settings).await.unwrap();
        assert_eq!(core.mcp_tunnel_status().await.unwrap().state, "off");
        assert!(!alive(&second));
        assert!(rpc(&token, "tools/list", json!({})).await.is_null());
    }
}

/// The real release, downloaded and run. OpenAI turns the made-up key down,
/// and that has to show as an error, not as connected.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads tunnel-client and contacts OpenAI"]
async fn the_real_client_installs_and_reports_a_rejected_key() {
    if !support::in_test_process(the_real_client_installs_and_reports_a_rejected_key, false) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let core = Core::start(crate::config::Paths::for_tests(dir.path()))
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
    settings.mcp_tunnel_id = format!("tunnel_{}", "0".repeat(32));
    core.set_settings(settings).await.unwrap();
    core.mcp_tunnel_set_key(format!("sk-invalid{}", "0".repeat(30)))
        .await
        .unwrap();
    core.mcp_tunnel_install().await.unwrap();
    let mut last = core.mcp_tunnel_status().await.unwrap();
    for _ in 0..60 {
        assert_ne!(last.state, "connected");
        if last.state == "error" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        last = core.mcp_tunnel_status().await.unwrap();
    }
    println!("{last:?}");
    assert_eq!(last.state, "error", "{last:?}");
    assert_eq!(last.restarts, 0, "{last:?}");
    // It got through to our server and was let in.
    let base = std::fs::read_to_string(core.tunnel_files().health()).unwrap();
    let health = reqwest::get(format!("{}/health?details=true", base.trim()))
        .await
        .unwrap();
    let health: Value = serde_json::from_slice(&health.bytes().await.unwrap()).unwrap();
    let probe = &health["components"]["mcp"]["details"]["startup_probe"];
    println!("{probe}");
    assert_eq!(probe["state"], "succeeded", "{health}");
    core.mcp_tunnel_shutdown();
}
