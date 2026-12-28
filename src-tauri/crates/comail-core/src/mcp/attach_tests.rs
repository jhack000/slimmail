//! `attach_to_draft`, called the way an MCP client does.

use super::*;
use crate::config::Paths;
use base64::Engine;

async fn world() -> (tempfile::TempDir, Core, i64) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::start(Paths::for_tests(dir.path())).await.unwrap();
    core.db
        .write(|c| {
            c.execute_batch(
                "INSERT INTO accounts
                   (id,email,provider,auth_kind,username,imap_host,imap_port,smtp_host,smtp_port,created_at)
                   VALUES (1,'me@test.dev','imap','password','me','h',993,'h',465,0);
                 INSERT INTO folders (id,account_id,imap_name,role) VALUES (1,1,'INBOX','inbox');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let args = json!({ "to": ["a@test.dev"], "subject": "Hi", "body": "Hello" });
    let made = call_as(&core, Caller::Mcp, "create_draft", args).await;
    let made: Value = serde_json::from_str(&made.unwrap()).unwrap();
    let id = made["draft_id"].as_i64().unwrap();
    (dir, core, id)
}

async fn set(core: &Core, change: impl FnOnce(&mut Settings)) {
    let mut s = core.get_settings().await.unwrap();
    change(&mut s);
    core.set_settings(s).await.unwrap();
}

/// Name and content of what the draft carries.
async fn carried(core: &Core, draft: i64) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for a in core.get_draft(draft).await.unwrap().attachments {
        let bytes = core.db.files().read(&a.file_path).await.unwrap();
        out.push((a.filename, bytes));
    }
    out
}

#[tokio::test]
async fn a_made_file_is_attached_and_removed() {
    let (_dir, core, id) = world().await;
    let text = base64::engine::general_purpose::STANDARD.encode(b"a,b");
    let add = json!({ "draft_id": id, "files": [{ "filename": "../x/list.csv", "content_base64": text }] });
    // Also through the tunnel, once it may write drafts.
    assert!(
        call_as(&core, Caller::Tunnel, ATTACH, add.clone())
            .await
            .is_err()
    );
    set(&core, |s| {
        s.mcp_tunnel_read = true;
        s.mcp_tunnel_drafts = true;
    })
    .await;
    call_as(&core, Caller::Tunnel, ATTACH, add).await.unwrap();
    let now = carried(&core, id).await;
    assert_eq!(now.len(), 1);
    assert!(now[0].0.ends_with("list.csv") && !now[0].0.contains('/'));
    assert_eq!(now[0].1, b"a,b");
    // Editing the text keeps the file.
    let edit = json!({ "draft_id": id, "body": "New" });
    call_as(&core, Caller::Mcp, "update_draft", edit)
        .await
        .unwrap();
    assert_eq!(carried(&core, id).await, now);

    let remove = |name: &str| json!({ "draft_id": id, "remove": [name] });
    assert!(
        call_as(&core, Caller::Mcp, ATTACH, remove("other"))
            .await
            .is_err()
    );
    call_as(&core, Caller::Mcp, ATTACH, remove(&now[0].0))
        .await
        .unwrap();
    assert!(carried(&core, id).await.is_empty());
}

#[tokio::test]
async fn a_local_file_needs_its_own_switch_and_never_goes_through_the_tunnel() {
    let (dir, core, id) = world().await;
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().join("quote.pdf");
    std::fs::write(&file, b"pdf").unwrap();
    let add =
        |p: &std::path::Path| json!({ "draft_id": id, "files": [{ "path": p.to_str().unwrap() }] });

    let refused = call_as(&core, Caller::Mcp, ATTACH, add(&file))
        .await
        .unwrap_err();
    assert!(refused.contains("turned off"), "{refused}");
    set(&core, |s| {
        s.mcp_allow_files = true;
        s.mcp_tunnel_read = true;
        s.mcp_tunnel_drafts = true;
    })
    .await;
    for caller in [Caller::Tunnel, Caller::Assistant] {
        assert!(call_as(&core, caller, ATTACH, add(&file)).await.is_err());
    }
    let shown = |caller| {
        let s = Settings {
            mcp_tunnel_read: true,
            mcp_tunnel_drafts: true,
            ..Settings::default()
        };
        let tools = list(caller, s);
        let tool = tools.into_iter().find(|t| t["name"] == ATTACH).unwrap();
        let file = &tool["inputSchema"]["properties"]["files"]["items"]["properties"];
        !file["path"].is_null()
    };
    assert!(shown(Caller::Mcp) && !shown(Caller::Tunnel));

    // Neither the app's own data, a folder, a share nor a relative path, and
    // one bad file keeps the good one off too.
    let own = dir.path().join("own.txt");
    std::fs::write(&own, b"x").unwrap();
    for bad in [
        core.paths.db_file(),
        outside.path().to_path_buf(),
        "//server/share/a.txt".into(),
        r"\\server\share\a.txt".into(),
        "quote.pdf".into(),
    ] {
        let both = json!({ "draft_id": id, "files": [
            { "path": file.to_str().unwrap() }, { "path": bad.to_str().unwrap() }
        ] });
        assert!(
            call_as(&core, Caller::Mcp, ATTACH, both).await.is_err(),
            "{bad:?}"
        );
    }
    assert!(carried(&core, id).await.is_empty());

    call_as(&core, Caller::Mcp, ATTACH, add(&file))
        .await
        .unwrap();
    assert_eq!(
        carried(&core, id).await,
        [("quote.pdf".to_string(), b"pdf".to_vec())]
    );
}

#[tokio::test]
async fn an_emails_attachment_is_reused_and_the_total_is_limited() {
    let (dir, core, id) = world().await;
    let stored = dir.path().join("received.txt");
    std::fs::write(&stored, b"received").unwrap();
    let path = stored.to_str().unwrap().to_string();
    core.db
        .write(move |c| {
            c.execute_batch(
                "INSERT INTO threads (id,account_id,subject_norm) VALUES (50,1,'s');
                 INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,date)
                   VALUES (50,1,50,1,5,'s',1);",
            )?;
            c.execute(
                "INSERT INTO attachments (id,message_id,part_id,filename,size,file_path)
                 VALUES (7,50,'2','bill.txt',8,?1)",
                [path],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let add = json!({ "draft_id": id, "files": [{ "attachment_id": 7 }] });
    call_as(&core, Caller::Mcp, ATTACH, add).await.unwrap();
    assert_eq!(
        carried(&core, id).await,
        [("bill.txt".to_string(), b"received".to_vec())]
    );

    set(&core, |s| s.mcp_allow_files = true).await;
    let outside = tempfile::tempdir().unwrap();
    let big = outside.path().join("big.bin");
    std::fs::write(&big, vec![0; ATTACH_LIMIT - 2]).unwrap();
    let add = json!({ "draft_id": id, "files": [{ "path": big.to_str().unwrap() }] });
    let refused = call_as(&core, Caller::Mcp, ATTACH, add).await.unwrap_err();
    assert!(refused.contains("25 MB"), "{refused}");
    assert_eq!(carried(&core, id).await.len(), 1);
}
