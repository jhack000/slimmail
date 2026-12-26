//! Import from Thunderbird: which accounts and mail files a profile has, and
//! copying that mail into Slim Email. Thunderbird's files are only ever read,
//! and its saved passwords are never touched.

mod import;
mod mbox;

pub(crate) use import::SharedImport;
pub use import::{ImportItem, ImportStatus};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::Core;
use crate::error::{CoreError, Result};
use crate::models::{Account, ImapSecurity};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceKind {
    Imap,
    Pop3,
    /// Thunderbird's "Local Folders".
    Local,
    /// Mail files of an account Thunderbird no longer has.
    Leftover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FolderKind {
    Inbox,
    Sent,
    Drafts,
    Junk,
    Trash,
    Other,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MailFile {
    /// Absolute path of the mail file; what an import request names.
    pub path: String,
    /// Folder path as shown in Thunderbird, such as "Inbox/Receipts".
    pub name: String,
    pub kind: FolderKind,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    /// The folder on disk that holds this account's mail.
    pub id: String,
    pub kind: SourceKind,
    pub label: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub username: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: ImapSecurity,
    pub smtp_host: String,
    pub smtp_port: u16,
    /// Signs in through the browser (Google, Microsoft) instead of a password.
    pub oauth: bool,
    /// POP: Thunderbird deletes mail from the server. `Some(0)` right after
    /// downloading it, otherwise after this many days.
    pub deletes_after_days: Option<u32>,
    /// The Slim Email account with this address, when there is one.
    pub account_id: Option<i64>,
    /// Whose mail this probably is, for mail without an address of its own.
    pub suggested_email: Option<String>,
    /// Stores one file per message, which can't be imported.
    pub unsupported: bool,
    pub folders: Vec<MailFile>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scan {
    pub found: bool,
    /// Thunderbird is open, so its files can change during an import.
    pub running: bool,
    pub sources: Vec<Source>,
}

fn thunderbird_dir() -> Option<PathBuf> {
    if cfg!(target_os = "windows") {
        dirs::config_dir().map(|d| d.join("Thunderbird"))
    } else if cfg!(target_os = "macos") {
        dirs::home_dir().map(|d| d.join("Library").join("Thunderbird"))
    } else {
        dirs::home_dir().map(|d| d.join(".thunderbird"))
    }
}

impl Core {
    /// Thunderbird's accounts and mail folders on this computer. Reads its
    /// settings and file sizes, not the mail.
    pub async fn thunderbird_scan(&self) -> Result<Scan> {
        let accounts = self.list_accounts().await?;
        tokio::task::spawn_blocking(move || match thunderbird_dir() {
            Some(dir) => scan(&dir, &accounts),
            None => Ok(Scan {
                found: false,
                running: false,
                sources: Vec::new(),
            }),
        })
        .await
        .map_err(|e| CoreError::Other(e.to_string()))?
    }
}

fn scan(root: &Path, accounts: &[Account]) -> Result<Scan> {
    let mut out = Scan {
        found: false,
        running: false,
        sources: Vec::new(),
    };
    for profile in profiles(root) {
        let Ok(prefs) = std::fs::read(profile.join("prefs.js")) else {
            continue;
        };
        out.found = true;
        out.running |= is_open(&profile);
        out.sources
            .extend(sources(&profile, &String::from_utf8_lossy(&prefs)));
    }
    for source in &mut out.sources {
        source.account_id = source.email.as_deref().and_then(|email| {
            accounts
                .iter()
                .find(|a| a.email.eq_ignore_ascii_case(email))
                .map(|a| a.id)
        });
    }
    Ok(out)
}

/// Thunderbird holds this file open with no sharing while it runs. Elsewhere
/// the lock is of another kind and we can't tell.
fn is_open(profile: &Path) -> bool {
    let lock = profile.join("parent.lock");
    cfg!(windows) && lock.is_file() && std::fs::File::open(lock).is_err()
}

fn profiles(root: &Path) -> Vec<PathBuf> {
    let ini = std::fs::read_to_string(root.join("profiles.ini")).unwrap_or_default();
    let mut found = Vec::new();
    for section in ini.split("\n[").filter(|s| {
        s.trim_start_matches('[')
            .get(..7)
            .is_some_and(|name| name.eq_ignore_ascii_case("profile"))
    }) {
        let value = |key: &str| {
            section
                .lines()
                .find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))
        };
        if let Some(path) = value("Path") {
            let path = if value("IsRelative") == Some("0") {
                PathBuf::from(path)
            } else {
                root.join(path)
            };
            if !found.contains(&path) {
                found.push(path);
            }
        }
    }
    found
}

/// `user_pref("name", value);` lines, values as plain text.
fn parse_prefs(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let inner = line.trim().strip_prefix("user_pref(")?.strip_suffix(");")?;
            let (name, value) = inner.split_once(',')?;
            let value = value.trim();
            let value = serde_json::from_str::<String>(value)
                .unwrap_or_else(|_| value.trim_matches('"').to_string());
            Some((name.trim().trim_matches('"').to_string(), value))
        })
        .collect()
}

fn sources(profile: &Path, prefs: &str) -> Vec<Source> {
    let prefs = parse_prefs(prefs);
    let get = |key: String| {
        prefs
            .get(&key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    };
    let number = |key: String| get(key).and_then(|v| v.parse::<u32>().ok());
    let mut out: Vec<Source> = Vec::new();
    let mut used = HashSet::new();

    let ids = get("mail.accountmanager.accounts".into()).unwrap_or_default();
    for account in ids.split(',').map(str::trim).filter(|a| !a.is_empty()) {
        let Some(server) = get(format!("mail.account.{account}.server")) else {
            continue;
        };
        let field = |name: &str| get(format!("mail.server.{server}.{name}"));
        let dir = match field("directory-rel").and_then(|d| d.strip_prefix("[ProfD]")) {
            Some(relative) => profile.join(relative),
            None => match field("directory") {
                Some(absolute) => PathBuf::from(absolute),
                None => continue,
            },
        };
        let kind = match field("type") {
            Some("imap") => SourceKind::Imap,
            Some("pop3") => SourceKind::Pop3,
            Some("none") => SourceKind::Local,
            // News and feeds hold no mail of the user's.
            _ => {
                used.insert(dir);
                continue;
            }
        };
        used.insert(dir.clone());

        let identity = get(format!("mail.account.{account}.identities"))
            .and_then(|ids| ids.split(',').next())
            .unwrap_or_default()
            .trim();
        let email = get(format!("mail.identity.{identity}.useremail")).map(str::to_string);
        let smtp = get(format!("mail.identity.{identity}.smtpServer"))
            .or_else(|| get("mail.smtp.defaultserver".into()))
            .unwrap_or_default();
        let host = field("hostname").unwrap_or_default().to_string();
        let starttls = kind == SourceKind::Imap && field("socketType") == Some("2");
        let imap_port = if kind == SourceKind::Imap {
            match (
                field("socketType"),
                number(format!("mail.server.{server}.port")),
            ) {
                // Unencrypted sign-in isn't offered here; the usual TLS port is.
                (None | Some("0"), _) => 993,
                (_, Some(port)) => port as u16,
                (Some("2"), None) => 143,
                _ => 993,
            }
        } else {
            993
        };
        let label = match kind {
            SourceKind::Local => "Local Folders".to_string(),
            _ => email.clone().unwrap_or_else(|| host.clone()),
        };
        out.push(Source {
            id: dir.to_string_lossy().into_owned(),
            kind,
            label,
            username: field("userName")
                .map(str::to_string)
                .or_else(|| email.clone())
                .unwrap_or_default(),
            display_name: get(format!("mail.identity.{identity}.fullName")).map(str::to_string),
            smtp_host: get(format!("mail.smtpserver.{smtp}.hostname"))
                .unwrap_or(&host)
                .to_string(),
            smtp_port: match (
                number(format!("mail.smtpserver.{smtp}.port")),
                get(format!("mail.smtpserver.{smtp}.try_ssl")),
            ) {
                (Some(port), _) => port as u16,
                (None, Some("3")) => 465,
                _ => 587,
            },
            imap_host: host,
            imap_port,
            imap_security: if starttls {
                ImapSecurity::Starttls
            } else {
                ImapSecurity::Tls
            },
            oauth: field("authMethod") == Some("10"),
            deletes_after_days: (kind == SourceKind::Pop3)
                .then(|| {
                    if field("leave_on_server") != Some("true") {
                        Some(0)
                    } else if field("delete_by_age_from_server") == Some("true") {
                        // Thunderbird's own default is 7 days.
                        Some(
                            number(format!("mail.server.{server}.num_days_to_leave_on_server"))
                                .unwrap_or(7),
                        )
                    } else {
                        None
                    }
                })
                .flatten(),
            account_id: None,
            suggested_email: None,
            unsupported: field("storeContractID").is_some_and(|s| s.contains("maildir")),
            folders: mail_files(&dir),
            email,
        });
    }

    let first_pop = out
        .iter()
        .find(|s| s.kind == SourceKind::Pop3)
        .and_then(|s| s.email.clone());
    for source in out.iter_mut().filter(|s| s.kind == SourceKind::Local) {
        source.suggested_email = first_pop.clone();
    }

    for parent in ["Mail", "ImapMail"] {
        let Ok(entries) = std::fs::read_dir(profile.join(parent)) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && !used.contains(p) && p.extension().is_none_or(|e| e != "sbd"))
            .collect();
        dirs.sort();
        for dir in dirs {
            let folders = mail_files(&dir);
            if folders.is_empty() {
                continue;
            }
            let name = file_name(&dir);
            // "example-1.org" and "example.org" were the same server.
            let suggested_email = out
                .iter()
                .filter(|s| s.kind != SourceKind::Leftover)
                .find(|s| base_name(&file_name(Path::new(&s.id))) == base_name(&name))
                .and_then(|s| s.email.clone().or_else(|| s.suggested_email.clone()));
            out.push(Source {
                id: dir.to_string_lossy().into_owned(),
                kind: SourceKind::Leftover,
                label: name,
                email: None,
                display_name: None,
                username: String::new(),
                imap_host: String::new(),
                imap_port: 993,
                imap_security: ImapSecurity::Tls,
                smtp_host: String::new(),
                smtp_port: 587,
                oauth: false,
                deletes_after_days: None,
                account_id: None,
                suggested_email,
                unsupported: false,
                folders,
            });
        }
    }
    out
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A folder name without the "-1" Thunderbird adds when the name is taken.
fn base_name(name: &str) -> String {
    let (stem, end) = match name.rsplit_once('.') {
        Some((stem, end)) => (stem, format!(".{end}")),
        None => (name, String::new()),
    };
    let stem = match stem.rsplit_once('-') {
        Some((head, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => stem,
    };
    format!("{stem}{end}").to_ascii_lowercase()
}

/// Every mail file under an account's folder. Subfolders of "Inbox" are in
/// "Inbox.sbd".
fn mail_files(dir: &Path) -> Vec<MailFile> {
    fn walk(
        dir: &Path,
        prefix: &str,
        top: Option<FolderKind>,
        depth: u32,
        out: &mut Vec<MailFile>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let (path, name) = (
                entry.path(),
                entry.file_name().to_string_lossy().into_owned(),
            );
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                if let Some(parent) = name.strip_suffix(".sbd").filter(|_| depth < 32) {
                    let kind = top.unwrap_or_else(|| folder_kind(parent));
                    walk(
                        &path,
                        &format!("{prefix}{parent}/"),
                        Some(kind),
                        depth + 1,
                        out,
                    );
                }
            } else if meta.len() > 0 && starts_like_mail(&path) {
                out.push(MailFile {
                    path: path.to_string_lossy().into_owned(),
                    // Only the bin and junk pass on what they are.
                    kind: match top {
                        Some(k @ (FolderKind::Junk | FolderKind::Trash)) => k,
                        Some(_) if prefix.eq_ignore_ascii_case("inbox/") => folder_kind(&name),
                        Some(_) => FolderKind::Other,
                        None => folder_kind(&name),
                    },
                    name: format!("{prefix}{name}"),
                    bytes: meta.len(),
                });
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", None, 0, &mut out);
    // Of two copies the first is kept, so the Inbox goes before the Junk.
    out.sort_by(|a, b| {
        let rank = |k: FolderKind| match k {
            FolderKind::Inbox => 0,
            FolderKind::Sent => 1,
            FolderKind::Other => 2,
            FolderKind::Drafts => 3,
            FolderKind::Junk => 4,
            FolderKind::Trash => 5,
        };
        (rank(a.kind), &a.name).cmp(&(rank(b.kind), &b.name))
    });
    out
}

fn starts_like_mail(path: &Path) -> bool {
    use std::io::Read;
    let mut start = [0u8; 5];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut start))
        .is_ok()
        && (&start == b"From " || &start == b"From\r" || &start[..] == b"From\n")
}

fn folder_kind(name: &str) -> FolderKind {
    match base_name(name).as_str() {
        "inbox" => FolderKind::Inbox,
        "sent" | "sent items" | "sent mail" | "sent messages" => FolderKind::Sent,
        "drafts" | "templates" => FolderKind::Drafts,
        "junk" | "spam" | "junk e-mail" | "junk email" | "bulk mail" => FolderKind::Junk,
        "trash" | "bin" | "deleted" | "deleted items" | "deleted messages" => FolderKind::Trash,
        _ => FolderKind::Other,
    }
}

#[cfg(test)]
mod tests;
