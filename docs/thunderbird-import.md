# Import from Thunderbird

Settings > Accounts > Import from Thunderbird brings over the accounts and mail
of Thunderbird on the same computer.

## Accounts

Slim Email reads Thunderbird's account settings and fills in the servers. It
does not read saved passwords, so enter each one once. Slim Email uses IMAP: a
POP account is connected over IMAP on the same server (port 993). Change the
server name if your provider uses another one.

Mail on the server then syncs as usual. There is no need to copy it.

## Old mail

A POP account's older mail often exists only in Thunderbird's files. "Copy mail"
adds it to the account you choose:

- It is stored only on this computer, so include Slim Email's data folder in
  your backups. Removing the account from Slim Email removes it as well.
- Inbox mail, your own folders and drafts appear under Done; Sent, Junk and
  Trash under Sent, Spam and Trash. Drafts can be read but not continued.
- Reading, starring, labelling, moving or deleting it is never sent to the mail
  server.
- If the server has the same message, you see the server's copy. The copied one
  shows again if the server's is deleted elsewhere.
- Messages you deleted in Thunderbird are left out, even if they are still in
  its files.
- No notifications, rules, AI checks or ChatGPT wake-ups run for it.

Close Thunderbird while copying. You can stop and copy again at any time; mail
that is already here is skipped. That is also how to pick up mail Thunderbird
downloaded later.

Mail Thunderbird stores as one file per message (maildir) can't be imported.

## POP accounts that keep deleting

If Thunderbird is set to delete POP mail from the server after some days, those
messages also disappear from Slim Email, because it shows what the server has.
Turn that off in Thunderbird's server settings, or stop using Thunderbird, once
the account is connected here.
