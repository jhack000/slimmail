// The ChatGPT tunnel as Settings sees it. The id check mirrors comail-core's
// mcp/tunnel.rs, which has the final say when the tunnel starts.

import type { McpTunnelStatus } from "../ipc/types";

/** `tunnel_` and what follows it, as the OpenAI platform shows it. */
export function isTunnelId(value: string): boolean {
  return /^tunnel_[A-Za-z0-9_-]{8,128}$/.test(value.trim());
}

export type TunnelStep = "client" | "id" | "key";

/** The setup steps still to do, in the order Settings lists them. */
export function missingTunnelSteps(
  status: Pick<McpTunnelStatus, "version" | "keySet">,
  tunnelId: string,
): TunnelStep[] {
  const missing: TunnelStep[] = [];
  if (!status.version) missing.push("client");
  if (!isTunnelId(tunnelId)) missing.push("id");
  if (!status.keySet) missing.push("key");
  return missing;
}

/** How often to ask for the status: quickly while it is about to change. */
export function tunnelPollMs(state: McpTunnelStatus["state"] | undefined): number {
  return state === "starting" || state === "error" ? 3_000 : 10_000;
}
