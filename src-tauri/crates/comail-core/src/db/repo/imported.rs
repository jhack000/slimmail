//! Mail that lives only on this computer (see 070_imported_mail.sql).

use crate::error::{CoreError, Result};
use crate::models::roles;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeSet, HashSet};

/// Parent of every folder made for imported mail.
pub const ROOT: &str = "Imported from Thunderbird";

pub fn is_imported(conn: &Connection, message_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM imported_messages WHERE message_id=?1)",
        [message_id],
        |r| r.get(0),
    )?)
}

pub fn mark(conn: &Connection, message_id: i64, account_id: i64, key: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO imported_messages(message_id,account_id,dedupe_key) VALUES(?1,?2,?3)",
        params![message_id, account_id, key],
    )?;
    Ok(())
}

pub fn keys(conn: &Connection, account_id: i64) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare("SELECT dedupe_key FROM imported_messages WHERE account_id=?1")?;
    Ok(stmt
        .query_map([account_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The thread of any copy of this message, so that a server copy and an
/// imported one share a conversation. `imported_only` leaves the usual
/// threading of server mail alone.
pub fn thread_of_copy(
    conn: &Connection,
    account_id: i64,
    message_id: &str,
    imported_only: bool,
) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT m.thread_id FROM messages m WHERE m.account_id=?1 AND m.message_id=?2
             AND m.thread_id IS NOT NULL
             AND (?3=0 OR EXISTS(SELECT 1 FROM imported_messages WHERE message_id=m.id)) LIMIT 1",
            params![account_id, message_id, imported_only],
            |r| r.get(0),
        )
        .optional()?)
}

/// Find or create a folder that exists only here. It counts as fully synced.
pub fn folder(conn: &Connection, account_id: i64, name: &str, role: Option<&str>) -> Result<i64> {
    let path = format!("{ROOT}/{name}");
    conn.execute(
        "INSERT INTO folders(account_id,imap_name,delimiter,role,backfill_done,local_only)
         VALUES(?1,?2,'/',?3,1,1) ON CONFLICT(account_id,imap_name) DO NOTHING",
        params![account_id, path, role],
    )?;
    conn.query_row(
        "SELECT id FROM folders WHERE account_id=?1 AND imap_name=?2 AND local_only=1",
        params![account_id, path],
        |r| r.get(0),
    )
    .optional()?
    // Only if the server itself has a folder of this very name.
    .ok_or_else(|| CoreError::Other(format!("the mail server already has a folder {path}")))
}

/// Where imported mail goes when asked to move to `target`: the local folder
/// that stands in for it. Mail kept here can't sit in a folder that syncs,
/// because the server doesn't have it.
pub fn stand_in(conn: &Connection, target: i64) -> Result<i64> {
    let (account, name, role, local) = conn.query_row(
        "SELECT account_id,imap_name,role,local_only FROM folders WHERE id=?1",
        [target],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, bool>(3)?,
            ))
        },
    )?;
    if local {
        return Ok(target);
    }
    let role = match role.as_deref() {
        Some(roles::ALL | roles::DRAFTS) => Some(roles::ARCHIVE.to_string()),
        _ => role,
    };
    let name = match role.as_deref() {
        Some(roles::INBOX) => "Moved to Inbox".into(),
        Some(roles::TRASH) => "Trash".into(),
        Some(roles::SPAM) => "Junk".into(),
        Some(roles::SENT) => "Sent".into(),
        Some(roles::ARCHIVE) => "Archive".into(),
        _ => crate::imap::utf7::decode(&name).into_owned(),
    };
    folder(conn, account, &name, role.as_deref())
}

/// Imported messages of a thread that are hidden behind a server copy.
pub fn hidden_in_thread(conn: &Connection, thread_id: i64) -> Result<Vec<(i64, Option<i64>)>> {
    let mut stmt = conn.prepare(
        "SELECT m.id,m.folder_id FROM messages m JOIN imported_messages i ON i.message_id=m.id
         WHERE m.thread_id=?1 AND NOT EXISTS(SELECT 1 FROM visible_messages v WHERE v.id=m.id)",
    )?;
    Ok(stmt
        .query_map([thread_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Permanently delete the imported mail of these threads that is in the Trash,
/// or whose server copy is. Returns (account, file) pairs left to clean up.
pub fn delete_trashed(conn: &mut Connection, thread_ids: &[i64]) -> Result<Vec<(i64, String)>> {
    let tx = conn.transaction()?;
    let mut paths = BTreeSet::new();
    for thread_id in thread_ids {
        let rows = {
            let mut stmt = tx.prepare(
                "SELECT m.id,m.account_id FROM messages m
                 JOIN imported_messages i ON i.message_id=m.id
                 LEFT JOIN folders f ON f.id=m.folder_id
                 WHERE m.thread_id=?1 AND (f.role='trash' OR EXISTS(
                    SELECT 1 FROM messages t JOIN folders tf ON tf.id=t.folder_id
                    WHERE t.account_id=m.account_id AND t.message_id=m.message_id AND t.id<>m.id
                      AND t.thread_id=m.thread_id AND tf.role='trash'))",
            )?;
            stmt.query_map([thread_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(i64, i64)>>>()?
        };
        for (id, account) in &rows {
            let mut stmt = tx.prepare(
                "SELECT raw_path FROM messages WHERE id=?1 AND raw_path IS NOT NULL
                 UNION SELECT file_path FROM attachments
                 WHERE message_id=?1 AND file_path IS NOT NULL",
            )?;
            for path in stmt.query_map([id], |r| r.get::<_, String>(0))? {
                paths.insert((*account, path?));
            }
            drop(stmt);
            super::messages::delete(&tx, *id)?;
        }
        if !rows.is_empty() {
            super::threads::recompute(&tx, *thread_id)?;
        }
    }
    tx.commit()?;
    Ok(paths.into_iter().collect())
}
