//! Reads Thunderbird's mail files (mbox) one message at a time.

use std::io::{self, BufRead};

/// Larger messages are counted but not kept in memory.
const MAX_MESSAGE: usize = 256 * 1024 * 1024;

const READ: u32 = 0x0001;
const STARRED: u32 = 0x0004;
/// Deleted, but not yet removed from the file by "Compact folders".
const EXPUNGED: u32 = 0x0008;
/// The same for an IMAP folder's copy (X-Mozilla-Status2).
const IMAP_DELETED: u32 = 0x0020_0000;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct MboxMessage {
    /// The message as it was received, without Thunderbird's own headers.
    pub raw: Vec<u8>,
    pub is_read: bool,
    pub is_starred: bool,
    pub deleted: bool,
    pub too_large: bool,
    /// When Thunderbird stored it, from the line above the message.
    pub stored_ms: Option<i64>,
}

pub struct MboxReader<R> {
    input: R,
    /// A line read ahead to tell whether the one before starts a message.
    peeked: Option<Vec<u8>>,
    started: bool,
    /// Date on the separator of the message to be read next.
    stored_ms: Option<i64>,
    /// Bytes of the file read so far.
    pub position: u64,
}

impl<R: BufRead> MboxReader<R> {
    pub fn new(input: R) -> Self {
        Self {
            input,
            peeked: None,
            started: false,
            stored_ms: None,
            position: 0,
        }
    }

    fn read_line(&mut self) -> io::Result<Option<Vec<u8>>> {
        if let Some(line) = self.peeked.take() {
            return Ok(Some(line));
        }
        let mut line = Vec::new();
        let n = self.input.read_until(b'\n', &mut line)?;
        self.position += n as u64;
        Ok((n > 0).then_some(line))
    }

    /// Text can contain a line starting with "From ", so a new message also
    /// needs a header right below it.
    fn header_follows(&mut self) -> io::Result<bool> {
        if self.peeked.is_none() {
            self.peeked = self.read_line()?;
        }
        Ok(self.peeked.as_deref().is_some_and(|line| {
            line.iter()
                .position(|b| *b == b':')
                .is_some_and(|colon| colon > 0 && line[..colon].iter().all(u8::is_ascii_graphic))
        }))
    }

    pub fn next_message(&mut self) -> io::Result<Option<MboxMessage>> {
        while !self.started {
            match self.read_line()? {
                None => return Ok(None),
                Some(line) => {
                    self.started = is_separator(&line, true) && self.header_follows()?;
                    self.stored_ms = separator_date(&line);
                }
            }
        }
        let mut message = MboxMessage {
            stored_ms: self.stored_ms.take(),
            ..Default::default()
        };
        let (mut in_headers, mut own_header, mut after_blank) = (true, false, false);
        loop {
            let Some(line) = self.read_line()? else {
                self.started = false;
                // A separator at the very end of the file has nothing below it.
                if message.raw.is_empty() && !message.too_large {
                    return Ok(None);
                }
                break;
            };
            if is_separator(&line, after_blank) && self.header_follows()? {
                self.stored_ms = separator_date(&line);
                break;
            }
            after_blank = matches!(line.as_slice(), b"\n" | b"\r\n");
            if in_headers {
                if after_blank {
                    in_headers = false;
                } else if line.starts_with(b" ") || line.starts_with(b"\t") {
                    if own_header {
                        continue;
                    }
                } else {
                    own_header = message.take_status(&line);
                    if own_header {
                        continue;
                    }
                }
            }
            // ">From " in the text is a "From " the mail file had to escape.
            let text = if !in_headers && is_escaped_from(&line) {
                &line[1..]
            } else {
                &line[..]
            };
            if message.raw.len() + text.len() > MAX_MESSAGE {
                message.too_large = true;
                message.raw = Vec::new();
            }
            if !message.too_large {
                message.raw.extend_from_slice(text);
            }
        }
        // The blank line that ends each message belongs to the file.
        for end in [&b"\r\n\r\n"[..], b"\n\n"] {
            if !in_headers && message.raw.ends_with(end) {
                message.raw.truncate(message.raw.len() - end.len() / 2);
                break;
            }
        }
        Ok(Some(message))
    }
}

impl MboxMessage {
    /// Reads one of Thunderbird's own headers; false for the mail's headers.
    fn take_status(&mut self, line: &[u8]) -> bool {
        let line = String::from_utf8_lossy(line);
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        let name = name.to_ascii_lowercase();
        let flags = u32::from_str_radix(value.trim(), 16).unwrap_or(0);
        match name.as_str() {
            "x-mozilla-status" => {
                self.is_read = flags & READ != 0;
                self.is_starred = flags & STARRED != 0;
                self.deleted |= flags & EXPUNGED != 0;
            }
            "x-mozilla-status2" => self.deleted |= flags & IMAP_DELETED != 0,
            "x-mozilla-keys" => {}
            _ => return false,
        }
        true
    }
}

fn is_escaped_from(line: &[u8]) -> bool {
    let quotes = line.iter().take_while(|b| **b == b'>').count();
    quotes > 0 && line[quotes..].starts_with(b"From ")
}

/// "From - Sat Jan 02 10:00:00 2021" (Thunderbird), "From " alone (newer
/// versions), or "From someone@example.com Sat Jan 02 10:00:00 2021".
fn is_separator(line: &[u8], after_blank: bool) -> bool {
    if !line.starts_with(b"From") {
        return false;
    }
    let rest = String::from_utf8_lossy(&line[4..]);
    if !rest.starts_with([' ', '\r', '\n']) {
        return false;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    let dated = words.iter().any(|w| is_time(w)) && words.iter().any(|w| is_year(w));
    if words.first() == Some(&"-") {
        return dated;
    }
    after_blank && (words.is_empty() || dated)
}

/// The end of a separator: "Jan 02 10:00:00 2021".
fn separator_date(line: &[u8]) -> Option<i64> {
    let line = String::from_utf8_lossy(line);
    let words: Vec<&str> = line.split_whitespace().collect();
    let date = words.get(words.len().checked_sub(4)?..)?.join(" ");
    chrono::NaiveDateTime::parse_from_str(&date, "%b %d %H:%M:%S %Y")
        .ok()
        .map(|d| d.and_utc().timestamp_millis())
}

fn is_time(word: &str) -> bool {
    let parts: Vec<&str> = word.split(':').collect();
    matches!(parts.len(), 2 | 3)
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit()))
}

fn is_year(word: &str) -> bool {
    word.len() == 4 && word.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<MboxMessage> {
        let mut reader = MboxReader::new(text.as_bytes());
        let mut out = Vec::new();
        while let Some(m) = reader.next_message().unwrap() {
            out.push(m);
        }
        assert_eq!(reader.position, text.len() as u64);
        out
    }

    #[test]
    fn splits_messages_and_reads_thunderbirds_flags() {
        let got = read(concat!(
            "From - Sat Jan 02 10:00:00 2021\r\n",
            "X-Mozilla-Status: 0005\r\nX-Mozilla-Status2: 00000000\r\n",
            "X-Mozilla-Keys: $label1   \r\n",
            "Subject: One\r\n folded\r\n\r\nHello\r\n>From here\r\n>>From there\r\n\r\n",
            "From - Sat Jan 02 10:00:00 2021\r\nX-Mozilla-Status: 0009\r\n",
            "Subject: Gone\r\n\r\nx\r\n\r\n",
            "From \r\nSubject: Three\r\n\r\nLast\r\n",
        ));
        assert_eq!(got.len(), 3);
        assert_eq!(
            String::from_utf8_lossy(&got[0].raw),
            "Subject: One\r\n folded\r\n\r\nHello\r\nFrom here\r\n>From there\r\n"
        );
        assert!(got[0].is_read && got[0].is_starred && !got[0].deleted);
        assert_eq!(got[0].stored_ms, Some(1_609_581_600_000));
        assert_eq!(got[2].stored_ms, None);
        assert!(got[1].deleted);
        assert_eq!(got[2].raw, b"Subject: Three\r\n\r\nLast\r\n");
        assert!(!got[2].is_read);
    }

    #[test]
    fn text_starting_with_from_does_not_split_a_message() {
        let got = read(concat!(
            "From - Sat Jan 02 10:00:00 2021\n",
            "Subject: A\n\nHi,\n\nFrom the whole team\nNote: thanks\n\n",
            "From 09:30 onwards\nPlan: lunch\n\n",
            "From \nnot a header\n",
        ));
        assert_eq!(got.len(), 1);
        assert!(got[0].raw.ends_with(b"not a header\n"));
    }

    #[test]
    fn empty_and_foreign_files_hold_no_mail() {
        assert!(read("").is_empty());
        assert!(read("just some notes\nFrom me\n").is_empty());
        assert!(read("From - Sat Jan 02 10:00:00 2021\n").is_empty());
    }
}
