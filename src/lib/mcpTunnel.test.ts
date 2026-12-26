import { describe, expect, it } from "vitest";
import en from "../i18n/locales/en/settings.json";
import es from "../i18n/locales/es/settings.json";
import fr from "../i18n/locales/fr/settings.json";
import vi from "../i18n/locales/vi/settings.json";
import zh from "../i18n/locales/zh/settings.json";
import { isTunnelId, missingTunnelSteps, tunnelPollMs } from "./mcpTunnel";

const ID = "tunnel_abcDEF_123-456";

describe("isTunnelId", () => {
  it("accepts ids as OpenAI shows them, with pasted spaces around them", () => {
    expect(isTunnelId(ID)).toBe(true);
    expect(isTunnelId(`  ${ID}\n`)).toBe(true);
    expect(isTunnelId(`tunnel_${"a".repeat(8)}`)).toBe(true);
    expect(isTunnelId(`tunnel_${"a".repeat(128)}`)).toBe(true);
  });

  it("rejects anything else", () => {
    for (const bad of [
      "",
      "tunnel_",
      `tunnel_${"a".repeat(7)}`,
      `tunnel_${"a".repeat(129)}`,
      "Tunnel_abcdefgh",
      "abcdefghijkl",
      "tunnel_abcd efgh",
      "tunnel_abcdéfgh",
      `https://platform.openai.com/${ID}`,
      `${ID}\n${ID}`,
    ]) {
      expect(isTunnelId(bad), bad).toBe(false);
    }
  });
});

describe("missingTunnelSteps", () => {
  it("lists what is left in the order of the steps", () => {
    expect(missingTunnelSteps({ version: null, keySet: false }, "")).toEqual(["client", "id", "key"]);
    expect(missingTunnelSteps({ version: "v0.0.23", keySet: false }, ID)).toEqual(["key"]);
    expect(missingTunnelSteps({ version: "v0.0.23", keySet: true }, "tunnel_x")).toEqual(["id"]);
    expect(missingTunnelSteps({ version: "v0.0.23", keySet: true }, ID)).toEqual([]);
  });
});

describe("tunnelPollMs", () => {
  it("polls faster while the tunnel is starting or failing", () => {
    expect(tunnelPollMs("starting")).toBe(3_000);
    expect(tunnelPollMs("error")).toBe(3_000);
    for (const state of ["off", "setup", "connected", undefined] as const) {
      expect(tunnelPollMs(state)).toBe(10_000);
    }
  });
});

describe("tunnel strings", () => {
  const flat = (value: unknown, path = ""): [string, string][] =>
    typeof value === "string"
      ? [[path, value]]
      : Object.entries(value as object).flatMap(([k, v]) => flat(v, `${path}.${k}`));
  const vars = (text: string) => [...text.matchAll(/\{\{\w+\}\}/g)].map((m) => m[0]).sort();

  it.each(Object.entries({ es, fr, vi, zh }))("%s has every key and placeholder", (_lng, catalog) => {
    const source = flat(en.mcp.tunnel);
    const translated = new Map(flat(catalog.mcp.tunnel));
    expect([...translated.keys()].sort()).toEqual(source.map(([k]) => k).sort());
    for (const [key, text] of source) {
      expect(vars(translated.get(key)!), key).toEqual(vars(text));
    }
  });
});
