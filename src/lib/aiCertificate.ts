// Certificates of AI servers that have their own certificate authority.

/** The server a certificate would be kept for (`host[:port]`), or null when
 *  `url` makes no use of one. Matches `Settings::ai_certificate_for` in Rust. */
export function certificateHost(url: string): string | null {
  try {
    const parsed = new URL(url.trim());
    return parsed.protocol === "https:" ? parsed.host : null;
  } catch {
    return null;
  }
}

/** PEM text of a certificate file, which may also be binary (DER). */
export function certificateText(bytes: Uint8Array): string {
  const text = new TextDecoder().decode(bytes);
  if (text.includes("-----BEGIN")) return text;
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  const lines = btoa(binary).match(/.{1,64}/g) ?? [];
  return ["-----BEGIN CERTIFICATE-----", ...lines, "-----END CERTIFICATE-----", ""].join("\n");
}
