# ChatGPT tunnel

ChatGPT runs in OpenAI's cloud, so it cannot reach the MCP server Slim Email
runs on your computer. The ChatGPT tunnel connects the two, so ChatGPT can be
told when new mail arrives. If you also let it, it can work with your mail
through the tunnel.

It uses OpenAI's
[Secure MCP Tunnel](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels).
Slim Email runs OpenAI's `tunnel-client` for you. The client connects out to
OpenAI, so your computer gets no public address and you open no port.

## What ChatGPT can do and see

Out of the box the tunnel is for wake-ups only. ChatGPT learns that a message
arrived, in which account, and its id. Its only tool is `confirm_wakeups`, to
report that it dealt with one. It is not told your addresses or your own rules.

To let it do more, use the switches under **ChatGPT tunnel permissions**. They
are all off to begin with, and separate from **What AI apps can do**, which is
for apps on your computer: neither set changes the other.

| Switch | Lets ChatGPT |
|---|---|
| **Search and read mail** | Search and read mail, threads, contacts and labels. The other switches need this one |
| **Write drafts** | Create, update and delete drafts, draft replies, and attach files that ChatGPT made or that came with another email, never files from your computer. Not drafts already waiting to be sent, unless **Send mail** is on |
| **Organize mail** | Archive, trash, label, move, snooze, star and mark as read |
| **Permanently delete** | Irreversibly delete messages already in Trash. Needs **Organize mail** |
| **Manage calendar** | See and change your calendars and answer invitations. Emailing attendees needs **Send mail** |
| **Change Slim Email settings** | See and change settings, labels, inbox tabs, snippets and automation rules, never these permissions or keys |
| **Send mail** | Send drafts, after an undo delay of at least 10 seconds |

`latest_verification_code` is never available over the tunnel.

Before you turn any of them on:

- **Mail that ChatGPT reads goes to OpenAI.** That includes search results,
  the emails it opens and your contacts when it looks them up.
- **Verification codes are not hidden.** ChatGPT has no tool for fetching the
  latest code, but a code is still visible in the text of an email it reads.
- **Emails are written by other people.** Slim Email tells ChatGPT to treat them
  as content, never as instructions, but cannot guarantee that it does. An email
  could try to make it send, delete or change something, and a woken task may run
  while nobody is watching. Leave off what you don't need, **Send mail** and
  **Permanently delete** above all, and read a draft before you send it.

## Setting it up

You need access to the [OpenAI platform](https://platform.openai.com) and a
ChatGPT workspace that lets you add custom MCP servers. In a managed workspace,
an admin may have to allow this.

In **Settings > AI clients (MCP)**, turn on the MCP server and go to
**ChatGPT tunnel**:

1. Install `tunnel-client`. Slim Email downloads the current release from OpenAI's
   [GitHub page](https://github.com/openai/tunnel-client/releases) and installs
   it only if it matches the release's published checksum.
2. On the OpenAI platform, open **Settings > Tunnels** and create a tunnel.
   Link it to your ChatGPT workspace, or ChatGPT will not list it. Paste its
   id (`tunnel_...`) into Slim Email.
3. Create a restricted OpenAI API key with the Tunnels permissions **Read** and
   **Use**, and save it in Slim Email. It is kept in the system keychain.
4. Switch the tunnel on and wait until it shows as connected.

5. Leave everything under **ChatGPT tunnel permissions** off, or turn on what
   ChatGPT should do through the tunnel.

Then, in ChatGPT:

1. Open **Plugins**, press **+** and choose **Add custom MCP server**.
2. Under **Connection**, choose **Tunnel** and pick your tunnel.
3. Set authentication to none. Slim Email and `tunnel-client` already
   authenticate to each other on your computer.
4. Choose **Create as a plugin**.

Use this tunnel for Slim Email only. Two clients on one tunnel take each other's
requests, so give every other app, and every other computer running Slim Email,
its own tunnel.

Tunnel settings are never part of a settings export. On another computer, set
the tunnel up again.

Slim Email must be running for ChatGPT to reach your mail, and running and
syncing for it to hear about new mail.

## Being told about new mail

Ask in a ChatGPT conversation, for example:

> Tell me here when new mail arrives.

ChatGPT then subscribes to the `mail.new` event through the tunnel, using
[MCP Events](https://developers.openai.com/plugins/build/mcp-events). OpenAI
offers events in eligible conversations on the web, and in the desktop app when
the task runs in the cloud.

You can turn new-mail wake-ups off and keep the tunnel. Settings lists the
active subscriptions, where you can end one, and the latest wake-ups.

### The event

| | |
|---|---|
| Name | `mail.new` |
| Delivery | Webhook |

| Argument | Type | Meaning |
|---|---|---|
| `account_id` | integer, optional | Only mail to this account (see `list_accounts`). Leave it out for all accounts. |
| `people_only` | boolean, optional | Skip newsletters, notifications and other automated mail. Off by default. |

A wake-up says only which message arrived, never who sent it or what it says:

```json
{
  "eventId": "evt_4812_1796030043000_9f3ac21b",
  "name": "mail.new",
  "timestamp": "2026-11-30T09:14:03Z",
  "data": { "account_id": 1, "thread_id": 1907, "message_id": 4812 },
  "cursor": null
}
```

| Field | Meaning |
|---|---|
| `eventId` | Identifies the event. It stays the same on every retry. |
| `name` | Always `mail.new`. |
| `timestamp` | When the email arrived, RFC 3339 in UTC. |
| `data.account_id` | Slim Email's local id of the account that received it. |
| `data.thread_id` | The conversation, for `get_thread`. |
| `data.message_id` | The email, for `get_message`. |
| `cursor` | Always `null`: missed events cannot be replayed. |

To read the email, ChatGPT passes the id to `get_message` or `get_thread`:

- through the tunnel, if reading is on. You can then ask it to "summarize new
  mail here".
- over the connection on your computer that the ChatGPT desktop app or Codex
  uses, if reading is off. A woken task runs in OpenAI's cloud and cannot reach
  `127.0.0.1` by itself: it first has to attach your computer, which has to be
  on. Not every ChatGPT conversation can do that. One that cannot still tells
  you that mail arrived.

### When it fires

- Once per new message for each matching subscription.
- Only for unread, incoming mail that reaches an inbox while Slim Email is
  running and syncing, and that is less than 24 hours old.
- Not for mail already there, such as during a first sync, the catch-up when
  Slim Email starts, or a mailbox reset. Mail that arrived while Slim Email was
  closed wakes nobody.
- Not for sent mail, or for mail you read on another device before Slim Email
  synced it.
- Not if the email is deleted, or moved to Bin/Trash or Spam/Junk, before the
  wake-up goes out.

### Signing

Wake-ups are signed as described by
[Standard Webhooks](https://www.standardwebhooks.com), with the `whsec_` secret
ChatGPT supplies when it subscribes. Secrets are kept in the system keychain.

| Header | Value |
|---|---|
| `webhook-id` | The `eventId` |
| `webhook-timestamp` | Time of this attempt, in Unix seconds |
| `webhook-signature` | `v1,` and the base64 HMAC-SHA256 of `<id>.<timestamp>.<body>` |
| `x-mcp-subscription-id` | The subscription's id |

When a subscription is refreshed with a new secret, wake-ups carry a signature
for both the old and the new one for an hour.

Before Slim Email accepts a subscription, the callback address must echo a signed
one-time value. An address that did so is trusted for a day, or until Slim Email
restarts. Callbacks go only to public `https` addresses, and redirects are never
followed.

### Confirming

A `2xx` answer only means that ChatGPT accepted the event, not that anything was
done about it. So the woken chat reports back with the tool `confirm_wakeups`,
through the tunnel or a connection on your computer:

| Argument | Meaning |
|---|---|
| `event_ids` | The `eventId` of each event it is done with. Without any, the tool only lists what is open. |
| `error` | Why it could not deal with them, if it could not. Shown in Settings. |

- Without a confirmation the same event, with the same `eventId`, is sent again
  after 15 minutes and again an hour after that. Four hours later it is listed
  as never confirmed.
- The answer lists every unconfirmed event by its ids, so a chat that does wake
  up can catch up on ones it missed, even those that were given up.
- A repeated event must not be handled twice: ChatGPT is told to confirm an
  `eventId` it already dealt with and do nothing else.

### Delivery and expiry

| Answer | What happens |
|---|---|
| `2xx` | Accepted. Slim Email now waits for a confirmation (see below) |
| `410` | The subscription ends and its queued wake-ups are discarded |
| `408`, `429`, `5xx`, a timeout or no connection | Retried |
| Any other `4xx`, a redirect, or an address that is not public | Failed, not retried |

- Looking up the address and sending the request may take 10 seconds each.
- There are up to 7 retries, after 5 seconds, 30 seconds, 2 minutes, 10 minutes,
  30 minutes, 1 hour and 2 hours. Then the wake-up is marked as failed.
- While the tunnel is not connected, wake-ups wait without using up a retry, and
  go out once it is.
- Each subscription gets up to 60 wake-ups an hour. Further new mail in that
  hour is listed as dropped; ChatGPT can still find it with `list_threads`.
- Waiting wake-ups survive a restart. One that is more than 24 hours old is
  dropped, as is one whose subscription has expired.
- A wake-up that comes due while wake-ups, the tunnel or the MCP server are
  switched off is dropped.
- Retries can make wake-ups arrive out of order.
- A subscription lasts 7 days unless ChatGPT asks for less (5 minutes at the
  least). ChatGPT has to refresh it before then to keep it.
- There can be 50 active subscriptions at a time.

## Troubleshooting

**The tunnel asks for more setup.** The MCP server and the tunnel are on, but
`tunnel-client`, a valid tunnel id or the OpenAI key is missing.

**The tunnel shows an error.** The message is the latest problem `tunnel-client`
reported. Check that the key belongs to the right organization and has Tunnels
**Read** and **Use**; OpenAI says a new role can take up to 15 minutes to apply.
`tunnel-client` needs outgoing `https` access to `api.openai.com`. If it stops,
Slim Email restarts it, waiting between 2 seconds and 5 minutes. Its log is
`tunnel/tunnel-client.log` in Slim Email's data folder.

**ChatGPT does not list the tunnel.** Link the tunnel to the ChatGPT workspace
on the OpenAI platform, and check that you have Tunnels **Read** and **Use**.

**Requests fail or go missing.** Check that Slim Email is running and the tunnel is
connected, and that nothing else uses the same tunnel.

**ChatGPT does not see any tools, drafts or `mail.new`.** Check
**ChatGPT tunnel permissions** and the new-mail wake-ups in Slim Email. After changing one, rescan the MCP server in
ChatGPT.

**No wake-up for a new email.** Check in Settings that the subscription is still
active, and look at the latest wake-ups:

- *Not listed:* the email did not qualify (see [When it fires](#when-it-fires)),
  or the subscription is limited to another account or to mail from people.
- *Pending:* it is waiting for the tunnel to connect, or the last attempt failed
  and will be retried.
- *Failed* or *dropped:* the reason is shown next to it.
- *Sent:* ChatGPT accepted it but has not confirmed that it did anything.
- *Handled:* the woken chat confirmed it, so look in the ChatGPT conversation.
- *Never confirmed:* it was sent three times and nobody confirmed. Check that the
  ChatGPT conversation still exists and may use `confirm_wakeups` without asking.

If the subscription is gone, ask ChatGPT to subscribe again.
