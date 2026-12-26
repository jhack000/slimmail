// Browser-only stand-in for the Thunderbird import commands.
import type {
  Account,
  ThunderbirdImportItem,
  ThunderbirdImportStatus,
  ThunderbirdScan,
  ThunderbirdSource,
} from "./types";

const MB = 1024 * 1024;
const SECONDS = 6;

const source = (over: Partial<ThunderbirdSource>): ThunderbirdSource => ({
  id: "",
  kind: "pop3",
  label: "",
  email: null,
  displayName: "Sam Rivera",
  username: "",
  imapHost: "mail.example.org",
  imapPort: 993,
  imapSecurity: "tls",
  smtpHost: "mail.example.org",
  smtpPort: 465,
  oauth: false,
  deletesAfterDays: null,
  accountId: null,
  suggestedEmail: null,
  unsupported: false,
  folders: [],
  ...over,
});

const SOURCES: ThunderbirdSource[] = [
  source({
    id: "/tb/Mail/example.org",
    label: "sam@example.org",
    email: "sam@example.org",
    username: "sam@example.org",
    deletesAfterDays: 14,
    folders: [
      { path: "/tb/pop/Inbox", name: "Inbox", kind: "inbox", bytes: 7500 * MB },
      { path: "/tb/pop/Sent", name: "Sent", kind: "sent", bytes: 64 * MB },
      { path: "/tb/pop/Junk", name: "Junk", kind: "junk", bytes: 1020 * MB },
    ],
  }),
  source({
    id: "/tb/ImapMail/example.net",
    kind: "imap",
    label: "club@example.net",
    email: "club@example.net",
    username: "club@example.net",
    folders: [{ path: "/tb/imap/INBOX", name: "INBOX", kind: "inbox", bytes: 34 * MB }],
  }),
  source({
    id: "/tb/Mail/example-1.org",
    kind: "leftover",
    label: "example-1.org",
    suggestedEmail: "sam@example.org",
    folders: [{ path: "/tb/old/Inbox", name: "Inbox", kind: "inbox", bytes: 5700 * MB }],
  }),
];

let run: { started: number; total: number; stopped: number | null } | null = null;

export function mockThunderbirdScan(accounts: Account[]): ThunderbirdScan {
  return {
    found: true,
    running: false,
    sources: SOURCES.map((s) => ({
      ...s,
      accountId: accounts.find((a) => a.email === s.email)?.id ?? null,
    })),
  };
}

export function mockThunderbirdStatus(): ThunderbirdImportStatus {
  const elapsed = run ? ((run.stopped ?? Date.now()) - run.started) / 1000 : 0;
  const part = Math.min(1, elapsed / SECONDS);
  return {
    state: !run ? "idle" : run.stopped ? "cancelled" : part < 1 ? "running" : "done",
    folder: run ? "Inbox" : "",
    bytesDone: Math.round((run?.total ?? 0) * part),
    bytesTotal: run?.total ?? 0,
    imported: Math.round(48210 * part),
    skipped: Math.round(930 * part),
    deleted: Math.round(312 * part),
    failed: 0,
    incomplete: [],
    error: null,
  };
}

export function mockThunderbirdStart(items: ThunderbirdImportItem[]): ThunderbirdImportStatus {
  const chosen = new Set(items.map((i) => i.path));
  const total = SOURCES.flatMap((s) => s.folders)
    .filter((f) => chosen.has(f.path))
    .reduce((sum, f) => sum + f.bytes, 0);
  run = { started: Date.now(), total, stopped: null };
  return mockThunderbirdStatus();
}

export function mockThunderbirdCancel() {
  if (run && mockThunderbirdStatus().state === "running") run.stopped = Date.now();
}
