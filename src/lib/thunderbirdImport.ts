import type { Account, ThunderbirdImportItem, ThunderbirdSource } from "../ipc/types";

export interface SourceChoice {
  selected: boolean;
  /** Account the mail goes into; without one it is not imported. */
  accountId: number | null;
  /** Paths of folders left out. */
  skip: string[];
}

/** Mail that exists only in Thunderbird's files. An IMAP account's is on the
 *  server and arrives by itself once the account is connected. */
export const needsImport = (source: ThunderbirdSource) => source.kind !== "imap";

export function defaultChoices(
  sources: ThunderbirdSource[],
  accounts: Account[],
): Record<string, SourceChoice> {
  return Object.fromEntries(
    sources.map((source) => {
      const suggested = source.suggestedEmail?.toLowerCase();
      const accountId =
        source.accountId ?? accounts.find((a) => a.email.toLowerCase() === suggested)?.id ?? null;
      return [
        source.id,
        { selected: needsImport(source) && !source.unsupported, accountId, skip: [] },
      ];
    }),
  );
}

/** In scan order, which puts current accounts before old leftovers: of two
 *  copies of a message, the first one is kept. */
export function importItems(
  sources: ThunderbirdSource[],
  choices: Record<string, SourceChoice>,
): ThunderbirdImportItem[] {
  return sources.flatMap((source) => {
    const choice = choices[source.id];
    if (!choice?.selected || choice.accountId == null || source.unsupported) return [];
    const accountId = choice.accountId;
    return source.folders
      .filter((folder) => !choice.skip.includes(folder.path))
      .map((folder) => ({ path: folder.path, accountId }));
  });
}

export function chosenBytes(sources: ThunderbirdSource[], items: ThunderbirdImportItem[]): number {
  const chosen = new Set(items.map((item) => item.path));
  return sources
    .flatMap((source) => source.folders)
    .reduce((sum, folder) => sum + (chosen.has(folder.path) ? folder.bytes : 0), 0);
}
