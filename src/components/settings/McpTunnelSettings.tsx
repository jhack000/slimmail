// Settings > AI clients (MCP) > ChatGPT tunnel: sets up and watches OpenAI's
// tunnel-client, which the app runs so ChatGPT can reach the local MCP server
// and be woken when mail arrives.

import { useIsMutating, useMutation, useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { call } from "../../ipc/commands";
import { errorMessage } from "../../ipc/errors";
import type { McpTunnelStatus, Settings, WakeDelivery, WakeSubscription } from "../../ipc/types";
import { dateLocale } from "../../lib/dateLocale";
import { isTunnelId, missingTunnelSteps, tunnelPollMs } from "../../lib/mcpTunnel";
import { queryClient } from "../../queries/client";
import { useAccounts } from "../../queries/hooks";
import { updateSettings } from "../../queries/settings";
import { useUi } from "../../stores/ui";
import { FxInput } from "./betaKit";
import { Button, ConfirmButton, inputCls, SettingRow, SettingsGroup, Toggle } from "./panelKit";

const STATUS_KEY = ["mcpTunnelStatus"];
const INSTALL_KEY = ["mcpTunnelInstall"];

export const refreshTunnelStatus = () =>
  void queryClient.invalidateQueries({ queryKey: STATUS_KEY });

const toastError = (err: unknown) =>
  useUi.getState().pushToast({ kind: "error", message: errorMessage(err), durationMs: 6000 });

/** Run one action, say when it fails, and show the new status either way. */
async function act(action: () => Promise<unknown>): Promise<boolean> {
  try {
    await action();
    return true;
  } catch (err) {
    toastError(err);
    return false;
  } finally {
    refreshTunnelStatus();
  }
}

export function McpTunnelGroup({ settings }: { settings: Settings }) {
  const { t } = useTranslation();
  const { data: status } = useQuery({
    queryKey: STATUS_KEY,
    queryFn: () => call("mcp_tunnel_status", {}),
    refetchInterval: (query) => tunnelPollMs(query.state.data?.state),
  });

  const save = async (patch: Partial<Settings>) => {
    await updateSettings(patch);
    refreshTunnelStatus();
  };

  const missing = status ? missingTunnelSteps(status, settings.mcpTunnelId) : [];
  const on = settings.mcpTunnelEnabled;

  return (
    <SettingsGroup
      title={t("settings:mcp.tunnel.group")}
      description={t("settings:mcp.tunnel.intro")}
    >
      <InstallRow version={status?.version ?? null} loaded={status !== undefined} />
      <TunnelIdRow saved={settings.mcpTunnelId} onSave={(mcpTunnelId) => save({ mcpTunnelId })} />
      <KeyRow keySet={status?.keySet ?? false} />
      <SettingRow
        label={t("settings:mcp.tunnel.enable")}
        hint={
          missing.length > 0
            ? t("settings:mcp.tunnel.missing", {
                steps: missing.map((step) => t(`settings:mcp.tunnel.need.${step}`)).join(" · "),
              })
            : t("settings:mcp.tunnel.enableHint")
        }
      >
        <Toggle
          label={t("settings:mcp.tunnel.enable")}
          checked={on}
          // Off always works; on needs the three steps above.
          disabled={!on && (!status || missing.length > 0)}
          onChange={(mcpTunnelEnabled) => void save({ mcpTunnelEnabled })}
        />
      </SettingRow>
      {on && status && <StatusRow status={status} />}
      <SettingRow label={t("settings:mcp.tunnel.events")} hint={t("settings:mcp.tunnel.eventsHint")}>
        <Toggle
          label={t("settings:mcp.tunnel.events")}
          checked={settings.mcpTunnelEvents}
          onChange={(mcpTunnelEvents) => void save({ mcpTunnelEvents })}
        />
      </SettingRow>
      {status && (status.subscriptions.length > 0 || (on && settings.mcpTunnelEvents)) && (
        <Subscriptions subscriptions={status.subscriptions} />
      )}
      {status && status.deliveries.length > 0 && <Deliveries deliveries={status.deliveries} />}
      <div>
        <div className="text-base text-ink">{t("settings:mcp.tunnel.connect")}</div>
        <p className="mt-0.5 text-xs text-ink-faint">{t("settings:mcp.tunnel.connectSteps")}</p>
        <p className="mt-1 text-xs text-ink-faint">{t("settings:mcp.tunnel.connectAsk")}</p>
      </div>
    </SettingsGroup>
  );
}

/** The tunnel's own copy of the permission switches, in the same order. */
const PERMISSIONS = [
  { key: "mcpTunnelDrafts", text: "allowDrafts" },
  { key: "mcpTunnelActions", text: "allowActions" },
  { key: "mcpTunnelPermanentDelete", text: "allowPermanentDelete", needs: "mcpTunnelActions" },
  { key: "mcpTunnelCalendar", text: "allowCalendar" },
  { key: "mcpTunnelSettings", text: "allowSettings" },
  { key: "mcpTunnelSend", text: "allowSend" },
] as const;

/** What ChatGPT may do over the tunnel, apart from being woken. */
export function McpTunnelPermissionsGroup({ settings }: { settings: Settings }) {
  const { t } = useTranslation();
  const read = settings.mcpTunnelRead;
  return (
    <SettingsGroup
      title={t("settings:mcp.tunnel.permissionsGroup")}
      description={t("settings:mcp.tunnel.permissionsIntro")}
    >
      <SettingRow label={t("settings:mcp.allowRead")} hint={t("settings:mcp.tunnel.readHint")}>
        <Toggle
          label={t("settings:mcp.allowRead")}
          checked={read}
          onChange={(mcpTunnelRead) => void updateSettings({ mcpTunnelRead })}
        />
      </SettingRow>
      {PERMISSIONS.map((p) => {
        // Without what it builds on, a switch does nothing: show it as off.
        const usable = read && (!("needs" in p) || settings[p.needs]);
        return (
          <SettingRow
            key={p.key}
            label={t(`settings:mcp.${p.text}`)}
            hint={t(`settings:mcp.${p.text}Hint`)}
          >
            <Toggle
              label={t(`settings:mcp.${p.text}`)}
              checked={usable && settings[p.key]}
              disabled={!usable}
              onChange={(on) => void updateSettings({ [p.key]: on })}
            />
          </SettingRow>
        );
      })}
    </SettingsGroup>
  );
}

function InstallRow({ version, loaded }: { version: string | null; loaded: boolean }) {
  const { t } = useTranslation();
  // A mutation, so a download still shows as running after leaving the page
  // and coming back.
  const install = useMutation({
    mutationKey: INSTALL_KEY,
    mutationFn: () => call("mcp_tunnel_install", {}),
    onSuccess: () =>
      useUi.getState().pushToast({ kind: "info", message: t("settings:mcp.tunnel.installed") }),
    onError: toastError,
    onSettled: refreshTunnelStatus,
  });
  const busy = useIsMutating({ mutationKey: INSTALL_KEY }) > 0;
  return (
    <SettingRow
      label={t("settings:mcp.tunnel.install")}
      hint={busy ? t("settings:mcp.tunnel.installing") : t("settings:mcp.tunnel.installHint")}
    >
      <div className="flex items-center gap-2">
        {version && <span className="font-mono text-xs text-ink-muted">{version}</span>}
        <Button
          size="sm"
          variant={loaded && !version ? "primary" : "secondary"}
          disabled={!loaded}
          busy={busy}
          onClick={() => install.mutate()}
        >
          {version ? t("settings:mcp.tunnel.updateButton") : t("settings:mcp.tunnel.installButton")}
        </Button>
      </div>
    </SettingRow>
  );
}

function TunnelIdRow({ saved, onSave }: { saved: string; onSave: (id: string) => Promise<void> }) {
  const { t } = useTranslation();
  const [id, setId] = useState(saved);
  const [invalid, setInvalid] = useState(false);
  useEffect(() => {
    setId(saved);
    setInvalid(false);
  }, [saved]);

  const commit = () => {
    const next = id.trim();
    // Empty clears it; anything else has to be a whole id.
    const bad = next !== "" && !isTunnelId(next);
    setInvalid(bad);
    if (bad) return;
    setId(next);
    if (next !== saved) void onSave(next);
  };

  return (
    <SettingRow stacked label={t("settings:mcp.tunnel.id")} hint={t("settings:mcp.tunnel.idHint")}>
      <FxInput
        mono
        fxSize="sm"
        className={`${inputCls} font-mono`}
        aria-label={t("settings:mcp.tunnel.id")}
        aria-invalid={invalid || undefined}
        placeholder="tunnel_..."
        spellCheck={false}
        autoComplete="off"
        value={id}
        onChange={(e) => {
          setId(e.target.value);
          setInvalid(false);
        }}
        onBlur={commit}
        onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
      />
      {invalid && (
        <p role="alert" className="mt-1.5 text-xs text-danger">
          {t("settings:mcp.tunnel.idInvalid")}
        </p>
      )}
    </SettingRow>
  );
}

function KeyRow({ keySet }: { keySet: boolean }) {
  const { t } = useTranslation();
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);

  const save = async () => {
    const value = key.trim();
    if (!value || busy) return;
    setBusy(true);
    // Once it is in the keychain the page has no use for it.
    if (await act(() => call("mcp_tunnel_set_key", { key: value }))) setKey("");
    setBusy(false);
  };

  return (
    <SettingRow stacked label={t("settings:mcp.tunnel.key")} hint={t("settings:mcp.tunnel.keyHint")}>
      <div className="flex items-center gap-2">
        <FxInput
          mono
          fxSize="sm"
          fxClassName="min-w-0 flex-1"
          className={`${inputCls} min-w-0 flex-1 font-mono`}
          type="password"
          aria-label={t("settings:mcp.tunnel.key")}
          placeholder={keySet ? t("settings:mcp.tunnel.keyReplace") : "sk-..."}
          spellCheck={false}
          autoComplete="off"
          value={key}
          onChange={(e) => setKey(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && void save()}
        />
        <Button size="sm" busy={busy} disabled={!key.trim()} onClick={() => void save()}>
          {t("settings:mcp.tunnel.keySave")}
        </Button>
        {keySet && (
          <>
            <span className="shrink-0 text-xs text-ink-muted">✓ {t("settings:mcp.tunnel.keySaved")}</span>
            <ConfirmButton
              label={t("settings:mcp.tunnel.keyRemove")}
              ariaLabel={t("settings:mcp.tunnel.keyRemoveLabel")}
              confirmLabel={t("settings:mcp.tunnel.keyRemoveConfirm")}
              onConfirm={() => void act(() => call("mcp_tunnel_set_key", { key: "" }))}
            />
          </>
        )}
      </div>
    </SettingRow>
  );
}

function StatusRow({ status }: { status: McpTunnelStatus }) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  const failed = status.state === "error";
  const restart = async () => {
    setBusy(true);
    await act(() => call("mcp_tunnel_restart", {}));
    setBusy(false);
  };
  return (
    <SettingRow
      label={t("settings:mcp.status")}
      hint={
        <>
          {status.error && <span className="block break-words text-danger">{status.error}</span>}
          {status.restarts > 0 && t("settings:mcp.tunnel.restarts", { count: status.restarts })}
        </>
      }
    >
      <div className="flex items-center gap-3">
        <span className="flex items-center gap-2 text-sm" role="status">
          <span
            aria-hidden="true"
            className={`inline-block h-2 w-2 rounded-full ${
              status.state === "connected" ? "bg-accent" : failed ? "bg-danger" : "bg-bg4"
            }`}
          />
          <span className={failed ? "text-danger" : "text-ink-muted"}>
            {t(`settings:mcp.tunnel.state.${status.state}`)}
          </span>
        </span>
        {status.state !== "off" && status.state !== "setup" && (
          <Button size="sm" busy={busy} onClick={() => void restart()}>
            {t("settings:mcp.tunnel.restart")}
          </Button>
        )}
      </div>
    </SettingRow>
  );
}

const formatTime = (at: number) =>
  new Intl.DateTimeFormat(dateLocale(), { dateStyle: "medium", timeStyle: "short" }).format(at);

function Subscriptions({ subscriptions }: { subscriptions: WakeSubscription[] }) {
  const { t } = useTranslation();
  const { data: accounts } = useAccounts();
  const [ending, setEnding] = useState<string | null>(null);
  const scope = (accountId: number | null) =>
    accountId === null
      ? t("settings:mcp.tunnel.allAccounts")
      : (accounts?.find((a) => a.id === accountId)?.email ?? t("settings:mcp.tunnel.unknownAccount"));
  const end = async (id: string) => {
    setEnding(id);
    await act(() => call("mcp_end_wake", { id }));
    setEnding(null);
  };
  return (
    <div>
      <div className="text-base text-ink">{t("settings:mcp.tunnel.subscriptions")}</div>
      {subscriptions.length === 0 ? (
        <p className="mt-0.5 text-xs text-ink-faint">{t("settings:mcp.tunnel.subscriptionsEmpty")}</p>
      ) : (
        <ul className="mt-2 flex flex-col gap-2">
          {subscriptions.map((s) => (
            <li key={s.id} className="flex items-center justify-between gap-4">
              <div className="min-w-0">
                <div className="truncate text-sm text-ink">
                  {scope(s.accountId)}
                  {s.peopleOnly && (
                    <span className="text-ink-muted"> · {t("settings:mcp.tunnel.peopleOnly")}</span>
                  )}
                </div>
                <div className="truncate text-xs text-ink-faint">
                  {s.host} · {t("settings:mcp.tunnel.until", { date: formatTime(s.expiresAt) })}
                </div>
              </div>
              <Button size="sm" busy={ending === s.id} onClick={() => void end(s.id)}>
                {t("settings:mcp.tunnel.end")}
              </Button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function Deliveries({ deliveries }: { deliveries: WakeDelivery[] }) {
  const { t } = useTranslation();
  return (
    <div>
      <div className="text-base text-ink">{t("settings:mcp.tunnel.deliveries")}</div>
      <ul className="mt-2 flex flex-col gap-1">
        {deliveries.map((d, i) => (
          <li key={`${d.at}-${i}`} className="flex items-center justify-between gap-4 text-sm">
            <span className="min-w-0 truncate" title={d.result ?? undefined}>
              <span
                className={
                  d.status === "failed" || d.status === "unconfirmed"
                    ? "text-danger"
                    : "text-ink-muted"
                }
              >
                {t(`settings:mcp.tunnel.delivery.${d.status}`)}
              </span>
              {d.result && d.status !== "sent" && (
                <span className="ml-2 text-xs text-ink-faint">{d.result}</span>
              )}
              {d.attempts > 1 && (
                <span className="ml-2 text-xs text-ink-faint">
                  {t("settings:mcp.tunnel.attempts", { count: d.attempts })}
                </span>
              )}
            </span>
            <span className="shrink-0 text-xs text-ink-faint">{formatTime(d.at)}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
