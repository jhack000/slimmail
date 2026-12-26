// Settings > Accounts > "Import from Thunderbird": connect its accounts here,
// then copy the mail that only exists in its files on this computer.

import { useQuery } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { call } from "../../ipc/commands";
import { errorMessage } from "../../ipc/errors";
import type { Account, ThunderbirdSource } from "../../ipc/types";
import { formatSize } from "../../lib/format";
import {
  chosenBytes,
  defaultChoices,
  importItems,
  needsImport,
  type SourceChoice,
} from "../../lib/thunderbirdImport";
import { queryClient } from "../../queries/client";
import { useAccounts } from "../../queries/hooks";
import { useUi } from "../../stores/ui";
import { Button } from "../ui/Button";
import { Checkbox, inputCls, Select } from "../ui/Field";
import { FxInput } from "./betaKit";
import { SettingRow, SettingsGroup } from "./panelKit";

const STATUS_KEY = ["thunderbirdImport"];

export function ThunderbirdImport() {
  const { t } = useTranslation();
  const { data: accounts = [] } = useAccounts();
  const [open, setOpen] = useState(false);
  const { data: scan, isFetching, error, refetch } = useQuery({
    queryKey: ["thunderbirdScan", accounts.map((a) => a.id)],
    queryFn: () => call("thunderbird_scan", {}),
    enabled: open,
    placeholderData: (previous) => previous,
    staleTime: Infinity,
    retry: false,
  });
  const { data: status } = useQuery({
    queryKey: STATUS_KEY,
    queryFn: () => call("thunderbird_import_status", {}),
    refetchInterval: (query) => (query.state.data?.state === "running" ? 1000 : false),
  });
  const running = status?.state === "running";
  const percent = status?.bytesTotal
    ? Math.round((100 * status.bytesDone) / status.bytesTotal)
    : 0;

  // Show the new mail once an import ends.
  const wasRunning = useRef(false);
  useEffect(() => {
    if (wasRunning.current && !running) void queryClient.invalidateQueries();
    wasRunning.current = running;
  }, [running]);

  const connectable = scan?.sources.filter((s) => s.email && s.accountId == null) ?? [];

  return (
    <SettingsGroup
      title={t("settings:thunderbird.title")}
      description={t("settings:thunderbird.description")}
    >
      <SettingRow
        label={t("settings:thunderbird.find")}
        hint={
          error
            ? errorMessage(error)
            : scan && !scan.found
              ? t("settings:thunderbird.notFound")
              : t("settings:thunderbird.findHint")
        }
      >
        <Button
          busy={isFetching}
          disabled={running}
          onClick={() => (open ? void refetch() : setOpen(true))}
        >
          {t(scan ? "settings:thunderbird.again" : "settings:thunderbird.look")}
        </Button>
      </SettingRow>

      {connectable.length > 0 && (
        <SettingRow
          stacked
          label={t("settings:thunderbird.accounts")}
          hint={t("settings:thunderbird.accountsHint")}
        >
          <div className="flex flex-col gap-4">
            {connectable.map((source) => (
              <ConnectSource key={source.id} source={source} />
            ))}
          </div>
        </SettingRow>
      )}

      {scan?.found && !running && (
        <ChooseMail
          sources={scan.sources}
          accounts={accounts}
          thunderbirdOpen={scan.running}
          onRecheck={() => void refetch()}
        />
      )}

      {status && status.state !== "idle" && (
        <SettingRow
          stacked
          label={t(`settings:thunderbird.state.${status.state}`)}
          hint={
            running
              ? t("settings:thunderbird.progress", {
                  folder: status.folder,
                  done: formatSize(status.bytesDone),
                  total: formatSize(status.bytesTotal),
                })
              : status.error
                ? errorMessage(status.error)
                : undefined
          }
        >
          <div className="flex flex-col gap-2 text-sm text-ink-muted">
            {running && (
              <div
                role="progressbar"
                aria-label={t("settings:thunderbird.state.running")}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={percent}
                className="h-1.5 w-full overflow-hidden rounded-full bg-bg2"
              >
                <div className="h-full bg-accent" style={{ width: `${percent}%` }} />
              </div>
            )}
            <span>
              {t("settings:thunderbird.counts", {
                imported: status.imported,
                skipped: status.skipped,
                deleted: status.deleted,
              })}
            </span>
            {status.failed > 0 && (
              <span>{t("settings:thunderbird.failed", { count: status.failed })}</span>
            )}
            {status.incomplete.length > 0 && (
              <span>
                {t("settings:thunderbird.incomplete", {
                  folders: [...new Set(status.incomplete)].join(", "),
                })}
              </span>
            )}
            {running && (
              <Button
                size="sm"
                className="self-start"
                onClick={() => void call("thunderbird_import_cancel", {})}
              >
                {t("settings:thunderbird.stop")}
              </Button>
            )}
          </div>
        </SettingRow>
      )}
    </SettingsGroup>
  );
}

/** One Thunderbird account that Slim Email doesn't have yet. */
function ConnectSource({ source }: { source: ThunderbirdSource }) {
  const { t } = useTranslation();
  const [host, setHost] = useState(source.imapHost);
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const email = source.email ?? "";

  const connect = async () => {
    setBusy(true);
    setError(null);
    try {
      await call("add_account_password", {
        args: {
          email,
          displayName: source.displayName,
          username: source.username || email,
          password,
          imapHost: host.trim(),
          imapPort: source.imapPort,
          smtpHost: source.smtpHost,
          smtpPort: source.smtpPort,
          imapSecurity: source.imapSecurity,
          trustedCertificate: null,
        },
      });
      setPassword("");
      await queryClient.invalidateQueries({ queryKey: ["accounts"] });
      useUi.getState().pushToast({
        kind: "info",
        message: t("onboarding:accountConnected", { email }),
      });
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      className="flex flex-col gap-1.5"
      onSubmit={(e) => {
        e.preventDefault();
        if (password && host.trim()) void connect();
      }}
    >
      <span className="text-sm font-medium text-ink">{email}</span>
      {source.oauth ? (
        <span className="text-xs text-ink-faint">{t("settings:thunderbird.oauth")}</span>
      ) : (
        <>
          <div className="flex items-center gap-2">
            <FxInput
              className={inputCls}
              aria-label={t("settings:thunderbird.server", { email })}
              value={host}
              onChange={(e) => setHost(e.target.value)}
            />
            <FxInput
              className={inputCls}
              type="password"
              autoComplete="off"
              aria-label={t("settings:thunderbird.password", { email })}
              placeholder={t("settings:thunderbird.passwordPlaceholder")}
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
            <Button type="submit" busy={busy} disabled={!password || !host.trim()}>
              {t("settings:thunderbird.connect")}
            </Button>
          </div>
          {error && <span className="text-xs text-danger">{error}</span>}
        </>
      )}
      {source.deletesAfterDays != null && (
        <span className="text-xs text-ink-faint">
          {source.deletesAfterDays === 0
            ? t("settings:thunderbird.popDeletesNow")
            : t("settings:thunderbird.popDeletes", { count: source.deletesAfterDays })}
        </span>
      )}
    </form>
  );
}

/** Which mail to copy, and into which account. */
function ChooseMail({
  sources,
  accounts,
  thunderbirdOpen,
  onRecheck,
}: {
  sources: ThunderbirdSource[];
  accounts: Account[];
  thunderbirdOpen: boolean;
  onRecheck: () => void;
}) {
  const { t } = useTranslation();
  const [edits, setEdits] = useState<Record<string, Partial<SourceChoice>>>({});
  const [busy, setBusy] = useState(false);
  const defaults = defaultChoices(sources, accounts);
  const choices: Record<string, SourceChoice> = Object.fromEntries(
    Object.entries(defaults).map(([id, choice]) => [id, { ...choice, ...edits[id] }]),
  );
  const edit = (id: string, change: Partial<SourceChoice>) =>
    setEdits((all) => ({ ...all, [id]: { ...all[id], ...change } }));
  const items = importItems(sources, choices);

  const start = async () => {
    setBusy(true);
    try {
      queryClient.setQueryData(STATUS_KEY, await call("thunderbird_import_start", { items }));
    } catch (err) {
      useUi.getState().pushToast({ kind: "error", message: errorMessage(err), durationMs: 6000 });
      onRecheck();
    } finally {
      setBusy(false);
    }
  };

  const listed = sources.filter((s) => s.folders.length > 0);
  if (listed.length === 0) return null;
  return (
    <SettingRow
      stacked
      label={t("settings:thunderbird.mail")}
      hint={t("settings:thunderbird.mailHint")}
    >
      <div className="flex flex-col gap-4">
        {listed.map((source) => {
          const choice = choices[source.id]!;
          return (
            <div key={source.id} className="flex flex-col gap-2">
              <div className="flex items-start justify-between gap-4">
                <Checkbox
                  checked={choice.selected}
                  disabled={source.unsupported}
                  onChange={(selected) => edit(source.id, { selected })}
                  label={
                    source.kind === "leftover"
                      ? t("settings:thunderbird.leftover", { name: source.label })
                      : source.label
                  }
                  hint={
                    source.unsupported
                      ? t("settings:thunderbird.unsupported")
                      : `${formatSize(source.folders.reduce((sum, f) => sum + f.bytes, 0))} · ${t(
                          needsImport(source)
                            ? "settings:thunderbird.onlyHere"
                            : "settings:thunderbird.onServer",
                        )}`
                  }
                />
                {choice.selected && (
                  <Select
                    aria-label={t("settings:thunderbird.into", { name: source.label })}
                    value={choice.accountId ?? ""}
                    onChange={(e) => edit(source.id, { accountId: Number(e.target.value) || null })}
                  >
                    <option value="">{t("settings:thunderbird.chooseAccount")}</option>
                    {accounts.map((a) => (
                      <option key={a.id} value={a.id}>
                        {a.email}
                      </option>
                    ))}
                  </Select>
                )}
              </div>
              {choice.selected && (
                <details className="ml-6 text-sm text-ink-muted">
                  <summary className="cursor-pointer">
                    {t("settings:thunderbird.folders", {
                      chosen: source.folders.length - choice.skip.length,
                      total: source.folders.length,
                    })}
                  </summary>
                  <div className="mt-2 flex flex-col gap-1.5">
                    {source.folders.map((folder) => (
                      <Checkbox
                        key={folder.path}
                        checked={!choice.skip.includes(folder.path)}
                        onChange={(on) =>
                          edit(source.id, {
                            skip: on
                              ? choice.skip.filter((p) => p !== folder.path)
                              : [...choice.skip, folder.path],
                          })
                        }
                        label={folder.name}
                        hint={formatSize(folder.bytes)}
                      />
                    ))}
                  </div>
                </details>
              )}
            </div>
          );
        })}
        {thunderbirdOpen && (
          <span className="text-sm text-ink">{t("errors:thunderbird_running")}</span>
        )}
        <div className="flex items-center gap-3">
          <Button
            variant="primary"
            busy={busy}
            disabled={items.length === 0 || thunderbirdOpen}
            onClick={() => void start()}
          >
            {t("settings:thunderbird.start")}
          </Button>
          {thunderbirdOpen ? (
            <Button onClick={onRecheck}>{t("settings:thunderbird.again")}</Button>
          ) : (
            <span className="text-xs text-ink-faint">
              {items.length > 0
                ? t("settings:thunderbird.size", { size: formatSize(chosenBytes(sources, items)) })
                : t("settings:thunderbird.nothingChosen")}
            </span>
          )}
        </div>
      </div>
    </SettingRow>
  );
}
