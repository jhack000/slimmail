#!/usr/bin/env bash
# Release step: sign a small file with the updater key before the long build,
# so a missing or wrong key is reported at once and by name. Passes the key on
# to the build without the spaces and line breaks a paste can add.
set -euo pipefail

fail() {
  echo "::error::$1"
  exit 1
}

key="$(printf '%s' "${UPDATER_KEY:-}" | tr -d '[:space:]')"
[ -n "$key" ] || fail "The secret TAURI_SIGNING_PRIVATE_KEY is missing or empty."
echo "::add-mask::$key"
[ -n "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD+set}" ] ||
  fail "TAURI_SIGNING_PRIVATE_KEY_PASSWORD does not reach the build; an empty one must still be set."

dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
echo test > "$dir/file"
TAURI_SIGNING_PRIVATE_KEY="$key" timeout 60 pnpm --silent tauri signer sign "$dir/file" \
  < /dev/null > "$dir/log" 2>&1 ||
  fail "TAURI_SIGNING_PRIVATE_KEY can't sign: it is not the whole private key file, or has another password."

# Both hold the key's id: a different key would make updates that installed
# apps refuse.
node -e '
  const fs = require("fs");
  const id = (text) =>
    Buffer.from(Buffer.from(text, "base64").toString().split("\n")[1], "base64")
      .subarray(2, 10).toString("hex");
  const conf = JSON.parse(fs.readFileSync("src-tauri/tauri.conf.json", "utf8"));
  if (id(fs.readFileSync(0, "utf8")) !== id(conf.plugins.updater.pubkey)) process.exit(1);
' < "$dir/file.sig" ||
  fail "TAURI_SIGNING_PRIVATE_KEY is not the key that belongs to pubkey in tauri.conf.json."

echo "TAURI_SIGNING_PRIVATE_KEY=$key" >> "$GITHUB_ENV"
echo "The updater key works."
