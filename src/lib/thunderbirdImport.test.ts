import { describe, expect, it } from "vitest";
import type { Account, ThunderbirdSource } from "../ipc/types";
import { chosenBytes, defaultChoices, importItems } from "./thunderbirdImport";

const source = (id: string, over: Partial<ThunderbirdSource>): ThunderbirdSource => ({
  id,
  kind: "pop3",
  label: id,
  email: null,
  displayName: null,
  username: "",
  imapHost: "",
  imapPort: 993,
  imapSecurity: "tls",
  smtpHost: "",
  smtpPort: 465,
  oauth: false,
  deletesAfterDays: null,
  accountId: null,
  suggestedEmail: null,
  unsupported: false,
  folders: [
    { path: `${id}/Inbox`, name: "Inbox", kind: "inbox", bytes: 10 },
    { path: `${id}/Junk`, name: "Junk", kind: "junk", bytes: 5 },
  ],
  ...over,
});
const accounts = [{ id: 7, email: "Me@test.dev" }] as Account[];

describe("Thunderbird import choices", () => {
  const sources = [
    source("pop", { accountId: 7 }),
    source("imap", { kind: "imap", accountId: 7 }),
    source("old", { kind: "leftover", suggestedEmail: "me@test.dev" }),
    source("unknown", { kind: "leftover" }),
    source("maildir", { accountId: 7, unsupported: true }),
  ];

  it("takes all mail that is only on this computer, junk included", () => {
    const items = importItems(sources, defaultChoices(sources, accounts));
    expect(items).toEqual([
      { path: "pop/Inbox", accountId: 7 },
      { path: "pop/Junk", accountId: 7 },
      { path: "old/Inbox", accountId: 7 },
      { path: "old/Junk", accountId: 7 },
    ]);
    expect(chosenBytes(sources, items)).toBe(30);
  });

  it("leaves out unticked folders and mail without an account", () => {
    const choices = defaultChoices(sources, accounts);
    choices.pop!.skip = ["pop/Junk"];
    choices.old!.accountId = null;
    expect(importItems(sources, choices)).toEqual([{ path: "pop/Inbox", accountId: 7 }]);
  });
});
