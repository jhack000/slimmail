//! Copies Thunderbird mail files into folders kept only on this computer.
//!
//! Running an import again adds only what is missing, so one that was stopped,
//! or that missed mail downloaded since, is simply repeated. Nothing here
//! notifies, wakes an AI or runs a rule: this is old mail.

use std::collections::{BTreeSet, HashSet};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::mbox::MboxReader;
use super::{FolderKind, MailFile};
use crate::Core;
use crate::db::Db;
use crate::db::repo;
use crate::db::repo::messages::{NewAttachment, NewMessage};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::mime::ParsedBody;
use crate::models::{now_ms, roles};

/// Messages per database transaction: small enough that the app stays quick.
const BATCH: usize = 100;
const BATCH_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportItem {
    /// A [`MailFile::path`] from the scan.
    pub path: String,
    pub account_id: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportStatus {
    /// idle | running | done | cancelled | failed
    pub state: String,
    pub folder: String,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub imported: u64,
    /// Already here from this or an earlier import.
    pub skipped: u64,
    /// Deleted in Thunderbird, though still in its file.
    pub deleted: u64,
    /// Could not be read.
    pub failed: u64,
    /// Files Thunderbird changed meanwhile, or that could not be opened.
    pub incomplete: Vec<String>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct ImportState {
    status: Mutex<ImportStatus>,
    cancel: AtomicBool,
}

impl ImportState {
    fn update(&self, f: impl FnOnce(&mut ImportStatus)) {
        f(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub(super) fn get(&self) -> ImportStatus {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if status.state.is_empty() {
            status.state = "idle".into();
        }
        status
    }
}

pub(super) struct Job {
    pub file: MailFile,
    pub account_id: i64,
    pub email: String,
    pub mail_dir: PathBuf,
}

impl Core {
    pub fn thunderbird_import_status(&self) -> ImportStatus {
        self.import.get()
    }

    pub fn thunderbird_import_cancel(&self) {
        self.import.cancel.store(true, Ordering::Relaxed);
    }

    pub async fn thunderbird_import_start(&self, items: Vec<ImportItem>) -> Result<ImportStatus> {
        let scan = self.thunderbird_scan().await?;
        if scan.running {
            return Err(CoreError::ActionRejected("Close Thunderbird first".into())
                .localized("thunderbird_running"));
        }
        let accounts = self.list_accounts().await?;
        let mut jobs = Vec::new();
        for item in items {
            // Only files the scan itself found are ever opened.
            let file = scan
                .sources
                .iter()
                .filter(|s| !s.unsupported)
                .flat_map(|s| &s.folders)
                .find(|f| f.path == item.path)
                .ok_or_else(|| CoreError::NotFound(format!("mail folder {}", item.path)))?;
            let account = accounts
                .iter()
                .find(|a| a.id == item.account_id)
                .ok_or_else(|| CoreError::NotFound(format!("account {}", item.account_id)))?;
            jobs.push(Job {
                file: file.clone(),
                account_id: account.id,
                email: account.email.to_lowercase(),
                mail_dir: self.paths.mail_dir(account.id),
            });
        }
        if jobs.is_empty() {
            return Err(CoreError::NotFound("mail folder to import".into()));
        }

        let mut busy = false;
        self.import.update(|s| {
            busy = s.state == "running";
            if !busy {
                *s = ImportStatus {
                    state: "running".into(),
                    bytes_total: jobs.iter().map(|j| j.file.bytes).sum(),
                    ..Default::default()
                };
            }
        });
        if busy {
            return Ok(self.import.get());
        }
        self.import.cancel.store(false, Ordering::Relaxed);

        let (db, state, bus) = (self.db.clone(), self.import.clone(), self.bus.clone());
        let runtime = tokio::runtime::Handle::current();
        let work = {
            let state = state.clone();
            move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(
                        &jobs,
                        &state,
                        |account, folder, batch| {
                            let db: Db = db.clone();
                            runtime.block_on(store(&db, account, folder, batch))
                        },
                        |account| {
                            runtime.block_on(db.read(move |c| repo::imported::keys(c, account)))
                        },
                    )
                }))
                .unwrap_or_else(|_| {
                    Err(CoreError::Other("the import stopped unexpectedly".into()))
                });
                state.update(|s| match result {
                    Ok(true) => s.state = "done".into(),
                    Ok(false) => s.state = "cancelled".into(),
                    Err(e) => {
                        tracing::warn!("thunderbird import failed: {e}");
                        s.state = "failed".into();
                        s.error = Some(e.to_ipc_json());
                    }
                });
                bus.emit(CoreEvent::MailUpdated {
                    thread_ids: Vec::new(),
                });
            }
        };
        // Deeply nested mail needs more stack than a worker thread has.
        let spawned = std::thread::Builder::new()
            .name("thunderbird-import".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(work);
        if let Err(e) = spawned {
            state.update(|s| s.state = "failed".into());
            return Err(e.into());
        }
        Ok(state.get())
    }
}

/// One message, parsed and with its file written, ready for the database.
pub(super) struct Prepared {
    key: String,
    path: PathBuf,
    size: usize,
    body: ParsedBody,
    is_read: bool,
    is_starred: bool,
    stored_ms: Option<i64>,
}

#[derive(Clone)]
pub(super) struct Target {
    pub id: i64,
    pub email: String,
}

#[derive(Clone)]
pub(super) struct TargetFolder {
    pub name: String,
    pub kind: FolderKind,
}

/// Returns false when cancelled.
pub(super) fn run(
    jobs: &[Job],
    state: &ImportState,
    mut store: impl FnMut(Target, TargetFolder, Vec<Prepared>) -> Result<()>,
    mut known_keys: impl FnMut(i64) -> Result<HashSet<String>>,
) -> Result<bool> {
    let mut known: std::collections::HashMap<i64, HashSet<String>> = Default::default();
    let mut before = 0u64;
    for job in jobs {
        let keys = match known.entry(job.account_id) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                std::fs::create_dir_all(&job.mail_dir)?;
                e.insert(known_keys(job.account_id)?)
            }
        };
        state.update(|s| {
            s.folder = job.file.name.clone();
            s.bytes_done = before;
        });
        let path = Path::new(&job.file.path);
        let stamp = |p: &Path| {
            std::fs::metadata(p)
                .ok()
                .map(|m| (m.len(), m.modified().ok()))
        };
        let at_start = stamp(path);
        let Ok(file) = std::fs::File::open(path) else {
            state.update(|s| s.incomplete.push(job.file.name.clone()));
            before += job.file.bytes;
            continue;
        };
        let mut reader = MboxReader::new(BufReader::with_capacity(1 << 20, file));
        let target = Target {
            id: job.account_id,
            email: job.email.clone(),
        };
        let folder = TargetFolder {
            name: job.file.name.clone(),
            kind: job.file.kind,
        };
        let (mut batch, mut batch_bytes) = (Vec::new(), 0);
        loop {
            let cancelled = state.cancel.load(Ordering::Relaxed);
            let message = if cancelled {
                None
            } else {
                match reader.next_message() {
                    Ok(message) => message,
                    Err(e) => {
                        tracing::warn!("reading a Thunderbird mail file failed: {e}");
                        state.update(|s| s.incomplete.push(job.file.name.clone()));
                        None
                    }
                }
            };
            let last = message.is_none();
            if let Some(message) = message {
                if message.deleted {
                    state.update(|s| s.deleted += 1);
                } else if message.too_large {
                    state.update(|s| s.failed += 1);
                } else {
                    let size = message.raw.len();
                    match prepare(message, keys, &job.mail_dir)? {
                        Outcome::Ready(prepared) => {
                            batch_bytes += size;
                            batch.push(*prepared);
                        }
                        Outcome::Known => state.update(|s| s.skipped += 1),
                        Outcome::Unreadable => state.update(|s| s.failed += 1),
                    }
                }
            }
            if !batch.is_empty() && (last || batch.len() >= BATCH || batch_bytes >= BATCH_BYTES) {
                let count = batch.len() as u64;
                store(target.clone(), folder.clone(), std::mem::take(&mut batch))?;
                batch_bytes = 0;
                state.update(|s| s.imported += count);
            }
            let done = before + reader.position.min(job.file.bytes);
            state.update(|s| s.bytes_done = done);
            if cancelled {
                return Ok(false);
            }
            if last {
                break;
            }
        }
        if stamp(path) != at_start {
            state.update(|s| s.incomplete.push(job.file.name.clone()));
        }
        before += job.file.bytes;
    }
    state.update(|s| s.bytes_done = s.bytes_total);
    Ok(true)
}

enum Outcome {
    Ready(Box<Prepared>),
    Known,
    Unreadable,
}

fn prepare(
    message: super::mbox::MboxMessage,
    keys: &mut HashSet<String>,
    dir: &Path,
) -> Result<Outcome> {
    let raw = message.raw;
    // Mail can hold anything; one message that upsets the parser must not
    // end the import.
    let parsed = std::panic::catch_unwind(|| crate::mime::parse_message(&raw));
    let Ok(Ok(body)) = parsed else {
        return Ok(Outcome::Unreadable);
    };
    let key = dedupe_key(&body, &raw);
    if !keys.insert(key.clone()) {
        return Ok(Outcome::Known);
    }
    // Named by its key, so repeating an interrupted import reuses the file.
    let path = dir.join(format!("import-{key}.eml"));
    std::fs::write(&path, &raw)?;
    Ok(Outcome::Ready(Box::new(Prepared {
        key,
        path,
        size: raw.len(),
        body,
        is_read: message.is_read,
        is_starred: message.is_starred,
        stored_ms: message.stored_ms,
    })))
}

/// The same message in two mail files is one message. Some senders reuse a
/// Message-ID, so its date, sender and subject have to match as well.
fn dedupe_key(body: &ParsedBody, raw: &[u8]) -> String {
    let headers = &body.headers;
    let mut hash = Sha256::new();
    match headers.message_id.as_deref().filter(|id| !id.is_empty()) {
        Some(id) => {
            let from = headers.from.as_ref().map(|f| f.email.to_lowercase());
            hash.update(format!(
                "{id}\n{:?}\n{from:?}\n{}",
                headers.date_ms, headers.subject
            ));
        }
        None => hash.update(raw),
    }
    hash.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) async fn store(
    db: &Db,
    account: Target,
    folder: TargetFolder,
    batch: Vec<Prepared>,
) -> Result<()> {
    db.write(move |conn| store_batch(conn, &account, &folder, &batch))
        .await
}

pub(super) fn store_batch(
    conn: &mut rusqlite::Connection,
    account: &Target,
    folder: &TargetFolder,
    batch: &[Prepared],
) -> Result<()> {
    let tx = conn.transaction()?;
    // Old mail belongs in "Done", not on top of today's Inbox.
    let role = match folder.kind {
        FolderKind::Sent => roles::SENT,
        FolderKind::Junk => roles::SPAM,
        FolderKind::Trash => roles::TRASH,
        FolderKind::Inbox | FolderKind::Drafts | FolderKind::Other => roles::ARCHIVE,
    };
    let folder_id = repo::imported::folder(&tx, account.id, &folder.name, Some(role))?;
    let unwanted = matches!(folder.kind, FolderKind::Junk | FolderKind::Trash);
    let mut threads = BTreeSet::new();
    for message in batch {
        let headers = &message.body.headers;
        let date = match headers.date_ms {
            Some(date) if date <= now_ms() + 86_400_000 => date,
            // Undated, or dated in the future.
            _ => message.stored_ms.unwrap_or(0),
        };
        let is_outgoing = folder.kind == FolderKind::Sent
            || headers
                .from
                .as_ref()
                .is_some_and(|f| f.email.eq_ignore_ascii_case(&account.email));
        let copy = match headers.message_id.as_deref() {
            Some(id) => repo::imported::thread_of_copy(&tx, account.id, id, false)?,
            None => None,
        };
        let thread_id = match copy {
            Some(id) => id,
            None => crate::sync::threading::resolve_thread(&tx, account.id, headers, date, None)?,
        };
        let has_attachments = message.body.attachments.iter().any(|a| !a.is_inline);
        let id = repo::messages::insert(
            &tx,
            &NewMessage {
                account_id: account.id,
                folder_id,
                uid: None,
                message_id: headers.message_id.clone(),
                gm_msgid: None,
                gm_thrid: None,
                subject: headers.subject.clone(),
                from: headers.from.clone(),
                to: headers.to.clone(),
                cc: headers.cc.clone(),
                bcc: headers.bcc.clone(),
                date,
                internal_date: None,
                is_read: message.is_read || is_outgoing,
                is_starred: message.is_starred,
                // Kept to read, not to carry on writing: a draft here would
                // be deleted outright when binned.
                is_draft: false,
                is_outgoing,
                is_automated: headers.is_automated,
                has_attachments,
                size: Some(message.size as i64),
                snippet: message.body.snippet.clone(),
                references: headers.references.clone(),
                list_unsubscribe: headers.list_unsubscribe.clone(),
                list_unsubscribe_post: headers.list_unsubscribe_post.clone(),
                sender_addr: headers.via.clone(),
            },
            thread_id,
        )?;
        repo::imported::mark(&tx, id, account.id, &message.key)?;
        // Rules are for new mail.
        tx.execute(
            "UPDATE messages SET automations_applied=1 WHERE id=?1",
            [id],
        )?;
        repo::messages::set_reply_to(&tx, id, &headers.reply_to)?;
        repo::messages::store_body(
            &tx,
            id,
            message.body.text.as_deref(),
            message.body.html.as_deref(),
            Some(&message.path.to_string_lossy()),
            has_attachments,
            Some(&message.body.snippet),
        )?;
        let attachments: Vec<NewAttachment> = message
            .body
            .attachments
            .iter()
            .map(|a| NewAttachment {
                message_id: id,
                part_id: Some(a.part_id.as_str()),
                filename: a.filename.as_deref(),
                mime_type: a.mime_type.as_deref(),
                size: Some(a.size),
                content_id: a.content_id.as_deref(),
                is_inline: a.is_inline,
            })
            .collect();
        repo::messages::replace_attachments(&tx, id, &attachments)?;
        repo::search::index_message(&tx, id)?;
        if !unwanted {
            if is_outgoing {
                for to in headers.to.iter().chain(&headers.cc) {
                    repo::contacts::harvest(&tx, account.id, to, true, date)?;
                }
            } else if let Some(from) = &headers.from {
                repo::contacts::harvest(&tx, account.id, from, false, date)?;
            }
        }
        threads.insert(thread_id);
    }
    for id in threads {
        repo::threads::recompute(&tx, id)?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) type SharedImport = Arc<ImportState>;
