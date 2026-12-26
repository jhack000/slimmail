import { describe, expect, it } from "vitest";
import { certificateHost, certificateText } from "./aiCertificate";

describe("certificateHost", () => {
  it("names the server of an https URL, with a port only when it is unusual", () => {
    expect(certificateHost(" https://Hub/llm/v1 ")).toBe("hub");
    expect(certificateHost("https://hub:443/v1")).toBe("hub");
    expect(certificateHost("https://hub:8443/v1")).toBe("hub:8443");
  });
  it("is null where no certificate is used", () => {
    for (const url of ["http://localhost:1234/v1", "apple://on-device", "", "hub"]) {
      expect(certificateHost(url)).toBeNull();
    }
  });
});

describe("certificateText", () => {
  it("keeps PEM and wraps DER", () => {
    const pem = "-----BEGIN CERTIFICATE-----\nAAEC\n-----END CERTIFICATE-----\n";
    expect(certificateText(new TextEncoder().encode(pem))).toBe(pem);
    expect(certificateText(new Uint8Array([0, 1, 2]))).toBe(pem);
  });
});
