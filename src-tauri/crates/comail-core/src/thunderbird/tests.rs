use super::import::{ImportState, Job, Target, run, store_batch};
use super::*;
use crate::db::repo;
use crate::db::testutil;
use crate::models::{ActionKind, Provider, roles};
use rusqlite::Connection;
use std::cell::RefCell;

const PREFS: &str = r#"
user_pref("mail.accountmanager.accounts", "account1,account2,account3");
user_pref("mail.account.account1.server", "server1");
user_pref("mail.account.account1.identities", "id1");
user_pref("mail.identity.id1.useremail", "me@test.dev");
user_pref("mail.identity.id1.fullName", "Zoë \"Z\"");
user_pref("mail.identity.id1.smtpServer", "smtp1");
user_pref("mail.smtpserver.smtp1.hostname", "out.test.dev");
user_pref("mail.smtpserver.smtp1.port", 465);
user_pref("mail.server.server1.type", "pop3");
user_pref("mail.server.server1.hostname", "pop.test.dev");
user_pref("mail.server.server1.port", 995);
user_pref("mail.server.server1.userName", "me");
user_pref("mail.server.server1.leave_on_server", true);
user_pref("mail.server.server1.delete_by_age_from_server", true);
user_pref("mail.server.server1.num_days_to_leave_on_server", 14);
user_pref("mail.server.server1.directory-rel", "[ProfD]Mail/pop.test-1.dev");
user_pref("mail.account.account2.server", "server2");
user_pref("mail.server.server2.type", "none");
user_pref("mail.server.server2.directory-rel", "[ProfD]Mail/Local Folders");
user_pref("mail.account.account3.server", "server3");
user_pref("mail.account.account3.identities", "id3");
user_pref("mail.identity.id3.useremail", "other@test.dev");
user_pref("mail.server.server3.type", "imap");
user_pref("mail.server.server3.hostname", "imap.test.dev");
user_pref("mail.server.server3.socketType", 2);
user_pref("mail.server.server3.directory-rel", "[ProfD]ImapMail/imap.test.dev");
"#;

fn mail(id: &str, subject: &str, extra: &str) -> String {
    format!(
        "From - Sat Jan 02 10:00:00 2021\r\nX-Mozilla-Status: 0001\r\n{extra}\
         Message-ID: <{id}@x>\r\nDate: Sat, 02 Jan 2021 10:00:00 +0000\r\n\
         From: Ann <ann@x.dev>\r\nTo: me@test.dev\r\nSubject: {subject}\r\n\r\nBody of {id}\r\n\r\n"
    )
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A Thunderbird folder with one profile.
fn thunderbird() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("Profiles/abc.default");
    write(
        &dir.path().join("profiles.ini"),
        "[Install1]\nDefault=Profiles/abc.default\n\n[Profile0]\nName=x\nIsRelative=1\nPath=Profiles/abc.default\n",
    );
    write(&p.join("prefs.js"), PREFS);
    let inbox = [
        mail("a", "Hello", ""),
        mail("b", "Lunch", ""),
        mail("gone", "Deleted", "X-Mozilla-Status: 0009\r\n"),
        mail("a", "Hello", ""),
    ]
    .concat();
    write(&p.join("Mail/pop.test-1.dev/Inbox"), &inbox);
    write(&p.join("Mail/pop.test-1.dev/Inbox.msf"), "index");
    write(&p.join("Mail/pop.test-1.dev/Empty"), "");
    write(
        &p.join("Mail/pop.test-1.dev/Inbox.sbd/Receipts"),
        &mail("r", "Receipt", ""),
    );
    write(&p.join("Mail/pop.test-1.dev/Junk"), &mail("j", "Win", ""));
    write(&p.join("Mail/pop.test.dev/Inbox"), &mail("old", "Old", ""));
    write(&p.join("ImapMail/imap.test.dev/INBOX"), &mail("i", "I", ""));
    dir
}

fn accounts() -> Vec<Account> {
    vec![Account {
        id: 1,
        email: "Me@test.dev".into(),
        display_name: None,
        provider: Provider::Imap,
        auth_kind: crate::models::AuthKind::Password,
        sync_state: "idle".into(),
    }]
}

#[test]
fn finds_accounts_servers_and_mail_files() {
    let dir = thunderbird();
    let scan = scan(dir.path(), &accounts()).unwrap();
    assert!(scan.found && !scan.running);
    let kinds: Vec<_> = scan.sources.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        [
            SourceKind::Pop3,
            SourceKind::Local,
            SourceKind::Imap,
            SourceKind::Leftover
        ]
    );
    let pop = &scan.sources[0];
    assert_eq!(pop.email.as_deref(), Some("me@test.dev"));
    assert_eq!(pop.display_name.as_deref(), Some("Zoë \"Z\""));
    assert_eq!((pop.username.as_str(), pop.account_id), ("me", Some(1)));
    // Slim Email reads over IMAP, whatever the POP port was.
    assert_eq!(
        (pop.imap_host.as_str(), pop.imap_port),
        ("pop.test.dev", 993)
    );
    assert_eq!(
        (pop.smtp_host.as_str(), pop.smtp_port),
        ("out.test.dev", 465)
    );
    assert_eq!(pop.deletes_after_days, Some(14));
    let folders: Vec<_> = pop
        .folders
        .iter()
        .map(|f| (f.name.as_str(), f.kind))
        .collect();
    assert_eq!(
        folders,
        [
            ("Inbox", FolderKind::Inbox),
            ("Inbox/Receipts", FolderKind::Other),
            ("Junk", FolderKind::Junk)
        ]
    );
    let imap = &scan.sources[2];
    assert_eq!(
        (imap.imap_port, imap.imap_security, imap.account_id),
        (143, ImapSecurity::Starttls, None)
    );
    assert_eq!(imap.deletes_after_days, None);
    let old = &scan.sources[3];
    assert_eq!(old.label, "pop.test.dev");
    assert_eq!(old.suggested_email.as_deref(), Some("me@test.dev"));
}

#[test]
fn no_thunderbird_is_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!scan(dir.path(), &[]).unwrap().found);
}

struct World {
    _thunderbird: tempfile::TempDir,
    data: tempfile::TempDir,
    jobs: Vec<Job>,
    db: RefCell<Connection>,
}

impl World {
    fn new() -> Self {
        let dir = thunderbird();
        let data = tempfile::tempdir().unwrap();
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE folders SET uidvalidity=7 WHERE id=1;
             INSERT INTO folders(id,account_id,imap_name,role,uidvalidity) VALUES
             (2,1,'Trash','trash',8),(3,1,'Archive','archive',9);",
        )
        .unwrap();
        let jobs = scan(dir.path(), &accounts())
            .unwrap()
            .sources
            .iter()
            .filter(|s| s.kind != SourceKind::Imap)
            .flat_map(|s| s.folders.clone())
            .map(|file| Job {
                file,
                account_id: 1,
                email: "me@test.dev".into(),
                mail_dir: data.path().join("mail/1"),
            })
            .collect();
        Self {
            _thunderbird: dir,
            data,
            jobs,
            db: RefCell::new(conn),
        }
    }

    fn import(&self) -> ImportStatus {
        let state = ImportState::default();
        let finished = run(
            &self.jobs,
            &state,
            |account: Target, folder, batch| {
                store_batch(&mut self.db.borrow_mut(), &account, &folder, &batch)
            },
            |account| repo::imported::keys(&self.db.borrow(), account),
        )
        .unwrap();
        assert!(finished);
        state.get()
    }

    fn one<T: rusqlite::types::FromSql>(&self, sql: &str) -> T {
        self.db.borrow().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn thread(&self, message_id: &str) -> i64 {
        self.one(&format!(
            "SELECT thread_id FROM messages WHERE message_id LIKE '%{message_id}@x%' LIMIT 1"
        ))
    }

    fn act(&self, thread: i64, kind: ActionKind) {
        crate::apply_thread_action(&mut self.db.borrow_mut(), thread, kind, None).unwrap();
    }

    /// What the server has: the same message, found by the normal sync.
    fn add_server_copy(&self, message_id: &str) {
        let db = self.db.borrow();
        let id: String = db
            .query_row(
                "SELECT message_id FROM messages WHERE message_id LIKE ?1",
                [format!("%{message_id}@x%")],
                |r| r.get(0),
            )
            .unwrap();
        let headers = crate::mime::parse_header_block(
            format!("Message-ID: <{id}>\r\nSubject: s\r\nFrom: ann@x.dev\r\n\r\n").as_bytes(),
        )
        .unwrap();
        assert_eq!(headers.message_id.as_ref(), Some(&id));
        let thread = crate::sync::threading::resolve_thread(&db, 1, &headers, 1000, None).unwrap();
        db.execute(
            "INSERT INTO messages(account_id,thread_id,folder_id,uid,message_id,date)
             VALUES(1,?1,1,50,?2,1000)",
            rusqlite::params![thread, id],
        )
        .unwrap();
        repo::threads::recompute(&db, thread).unwrap();
    }
}

#[test]
fn imports_once_with_bodies_and_files() {
    let world = World::new();
    let first = world.import();
    assert_eq!(
        (first.imported, first.skipped, first.deleted, first.failed),
        (5, 1, 1, 0)
    );
    assert_eq!(first.bytes_done, first.bytes_total);
    assert!(first.incomplete.is_empty());
    let again = world.import();
    assert_eq!((again.imported, again.skipped), (0, 6));

    assert_eq!(world.one::<i64>("SELECT COUNT(*) FROM messages"), 5);
    let raw: String = world.one("SELECT raw_path FROM messages WHERE subject='Hello'");
    assert!(Path::new(&raw).starts_with(world.data.path()));
    assert!(
        std::fs::read_to_string(raw)
            .unwrap()
            .starts_with("Message-ID")
    );
    assert_eq!(
        world.one::<String>(
            "SELECT trim(text_body, char(13)||char(10)) FROM message_bodies b
             JOIN messages m ON m.id=b.message_id WHERE m.subject='Hello'"
        ),
        "Body of a"
    );
    // Neither the Inbox, the rules nor the notifications see old mail.
    assert_eq!(
        world.one::<i64>("SELECT COUNT(*) FROM messages m JOIN folders f ON f.id=m.folder_id WHERE f.role='inbox'"),
        0
    );
    assert_eq!(
        world.one::<i64>("SELECT COUNT(*) FROM messages WHERE automations_applied=0"),
        0
    );
    assert_eq!(
        world.one::<i64>("SELECT COUNT(*) FROM notification_outbox"),
        0
    );
    assert_eq!(
        world.one::<i64>("SELECT COUNT(*) FROM threads WHERE routed_tab='pending'"),
        0
    );
}

#[test]
fn sync_and_the_move_menu_never_see_local_folders() {
    let world = World::new();
    world.import();
    let db = world.db.borrow();
    let mut server: Vec<i64> = repo::folders::list(&db, Some(1))
        .unwrap()
        .iter()
        .map(|f| f.id)
        .collect();
    server.sort();
    assert_eq!(server, [1, 2, 3]);
    for (role, id) in [(roles::ARCHIVE, 3), (roles::TRASH, 2)] {
        assert_eq!(
            repo::folders::by_role(&db, 1, role).unwrap().unwrap().id,
            id
        );
    }
    assert!(
        repo::folders::by_role(&db, 1, roles::SPAM)
            .unwrap()
            .is_none()
    );
}

#[test]
fn gmail_role_cleanup_leaves_the_local_trash_alone() {
    let world = World::new();
    let db = world.db.borrow();
    let local = repo::imported::folder(&db, 1, "Trash", Some(roles::TRASH)).unwrap();
    db.execute_batch(
        "UPDATE accounts SET provider='gmail';
         UPDATE folders SET role_source='special_use' WHERE id=2;",
    )
    .unwrap();
    repo::folders::normalize_roles(&db, Some(1)).unwrap();
    let folder = repo::folders::get(&db, local).unwrap().unwrap();
    assert_eq!(folder.role.as_deref(), Some(roles::TRASH));
    assert!(folder.imap_name.starts_with(repo::imported::ROOT));
}

#[test]
fn a_server_copy_replaces_the_imported_one_until_it_is_gone() {
    let world = World::new();
    world.import();
    let before = world.thread("a");
    world.add_server_copy("a");
    assert_eq!(
        world.one::<i64>("SELECT thread_id FROM messages WHERE uid=50"),
        before
    );
    let shown =
        "SELECT group_concat(COALESCE(uid,0)) FROM visible_messages WHERE message_id LIKE '%a@x%'";
    assert_eq!(world.one::<String>(shown), "50");
    // Thunderbird, or its 14-day rule, deletes it from the server.
    world
        .db
        .borrow()
        .execute("DELETE FROM messages WHERE uid=50", [])
        .unwrap();
    assert_eq!(world.one::<String>(shown), "0");
}

#[test]
fn actions_stay_on_this_computer_and_can_be_undone() {
    let world = World::new();
    world.import();
    let thread = world.thread("b");
    world.act(thread, ActionKind::MarkUnread);
    world.act(thread, ActionKind::Star);
    world.act(thread, ActionKind::Trash);
    let folder = "SELECT f.imap_name FROM messages m JOIN folders f ON f.id=m.folder_id WHERE m.subject='Lunch'";
    assert_eq!(
        world.one::<String>(folder),
        "Imported from Thunderbird/Trash"
    );
    // Nothing is left for the queue that talks to the server.
    assert_eq!(world.one::<i64>("SELECT COUNT(*) FROM pending_actions"), 3);
    assert_eq!(
        world.one::<i64>(
            "SELECT COUNT(*) FROM pending_actions WHERE state<>'done' OR finished_at IS NULL"
        ),
        0
    );
    let action = repo::actions::last_undoable(&world.db.borrow(), 0)
        .unwrap()
        .unwrap();
    assert_eq!(action.kind, "trash");
    crate::revert_action(&mut world.db.borrow_mut(), &action).unwrap();
    assert_eq!(
        world.one::<String>(folder),
        "Imported from Thunderbird/Inbox"
    );
    assert_eq!(
        world.one::<i64>("SELECT COUNT(*) FROM pending_actions WHERE state<>'done'"),
        0
    );
}

#[test]
fn deleting_for_good_takes_the_hidden_copy_along() {
    let world = World::new();
    world.import();
    let thread = world.thread("a");
    let file: String = world.one("SELECT raw_path FROM messages WHERE subject='Hello'");
    world.add_server_copy("a");
    world.act(thread, ActionKind::Trash);
    // The server's copy is queued for the server, the imported one is not.
    assert_eq!(
        world.one::<i64>("SELECT COUNT(*) FROM pending_actions WHERE state='pending'"),
        1
    );
    let files = repo::imported::delete_trashed(&mut world.db.borrow_mut(), &[thread]).unwrap();
    assert_eq!(files, [(1, file)]);
    assert_eq!(
        world.one::<i64>("SELECT COUNT(*) FROM messages WHERE message_id LIKE '%a@x%'"),
        1
    );

    // Mail that isn't in the Trash is left alone.
    let kept = world.thread("b");
    let files = repo::imported::delete_trashed(&mut world.db.borrow_mut(), &[kept]).unwrap();
    assert!(files.is_empty());
    assert_eq!(world.thread("b"), kept);
}

/// Reads real mail files without writing anything and prints only counts.
/// THUNDERBIRD_FILES=/path/Inbox:/path/Sent cargo test real_mail_files -- --ignored --nocapture
#[test]
#[ignore = "needs THUNDERBIRD_FILES"]
fn reads_real_mail_files() {
    const LIMIT: u64 = 250 * 1024 * 1024;
    for (n, path) in std::env::var("THUNDERBIRD_FILES")
        .unwrap()
        .split(':')
        .enumerate()
    {
        let file = std::fs::File::open(path).unwrap();
        let mut reader = super::mbox::MboxReader::new(std::io::BufReader::new(file));
        let (mut total, mut deleted, mut unreadable) = (0, 0, 0);
        let (mut no_id, mut no_date, mut no_sender, mut largest) = (0, 0, 0, 0);
        while reader.position < LIMIT
            && let Some(m) = reader.next_message().unwrap()
        {
            total += 1;
            largest = largest.max(m.raw.len());
            if m.deleted {
                deleted += 1;
                continue;
            }
            match std::panic::catch_unwind(|| crate::mime::parse_message(&m.raw)) {
                Ok(Ok(body)) => {
                    no_id += usize::from(body.headers.message_id.is_none());
                    no_date += usize::from(body.headers.date_ms.is_none());
                    no_sender += usize::from(body.headers.from.is_none());
                }
                _ => unreadable += 1,
            }
        }
        println!(
            "file {n}: {} MB, {total} messages, {deleted} deleted, {unreadable} unreadable, \
             {no_id} without id, {no_date} without date, {no_sender} without sender, largest {} KB",
            reader.position >> 20,
            largest >> 10
        );
    }
}
