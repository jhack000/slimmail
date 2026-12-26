// Trust an AI server's own certificate authority, such as a home server's.
// It counts for that server only; everything else keeps the public ones.

import { useRef } from "react";
import { useTranslation } from "react-i18next";
import { call } from "../../ipc/commands";
import { errorMessage } from "../../ipc/errors";
import type { Settings, TrustedCertificate } from "../../ipc/types";
import { certificateHost, certificateText } from "../../lib/aiCertificate";
import { queryClient } from "../../queries/client";
import { updateSettings } from "../../queries/settings";
import { useUi } from "../../stores/ui";
import { Button, ConfirmButton } from "./panelKit";

export function AiCertificate({ settings, url }: { settings: Settings; url: string }) {
  const { t } = useTranslation();
  const input = useRef<HTMLInputElement>(null);
  const host = certificateHost(url);
  if (!host) return null;
  const saved = settings.aiCertificates[host];

  const store = async (next: TrustedCertificate | null) => {
    const { [host]: _, ...others } = settings.aiCertificates;
    await updateSettings({ aiCertificates: next ? { ...others, [host]: next } : others });
    // Ask the server again: it may answer now.
    void queryClient.invalidateQueries({ queryKey: ["aiModels"] });
  };

  const pick = async (file: File) => {
    try {
      const pem = certificateText(new Uint8Array(await file.arrayBuffer()));
      await store(await call("ai_read_certificate", { pem }));
    } catch (err) {
      useUi.getState().pushToast({ kind: "error", message: errorMessage(err), durationMs: 6000 });
    }
  };

  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <div className="flex items-center gap-2">
        <Button size="sm" onClick={() => input.current?.click()}>
          {saved ? t("settings:ai.certificate.replace") : t("settings:ai.certificate.choose")}
        </Button>
        {saved && (
          <ConfirmButton
            label={t("settings:ai.certificate.remove")}
            confirmLabel={t("settings:ai.certificate.removeConfirm")}
            onConfirm={() => void store(null)}
          />
        )}
        <input
          ref={input}
          type="file"
          hidden
          accept=".pem,.crt,.cer,.der"
          aria-label={t("settings:ai.certificate.label")}
          onChange={(e) => {
            const file = e.target.files?.[0];
            // So that picking the same file again counts as a change.
            e.target.value = "";
            if (file) void pick(file);
          }}
        />
      </div>
      {saved && (
        <div className="text-xs text-ink-muted">
          {t("settings:ai.certificate.fingerprint")}
          <code className="mt-0.5 block font-mono break-all whitespace-pre-wrap">
            {saved.fingerprint}
          </code>
        </div>
      )}
      <span className="text-xs text-ink-faint">
        {saved
          ? t("settings:ai.certificate.savedHint", { host })
          : t("settings:ai.certificate.hint", { host })}
      </span>
    </div>
  );
}
