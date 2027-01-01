#!/usr/bin/env bash
# Signs one Windows file in place (Authenticode, SHA-256, with a timestamp, so the signature stays
# valid after the certificate ends). build.sh gives it to vpk as its sign command, for each file
# vpk signs: the app's executables and DLLs, Update.exe and Setup.exe.
# A DLL that already has a signature keeps it: Qt's are signed by The Qt Company and the C++
# runtime's by Microsoft, which every PC trusts. With our self-signed certificate in its place,
# Microsoft Defender scans each of them in full before the app may load it, and the first start
# after an install, an update or a reboot takes seconds longer.
# WINDOWS_SIGN_PFX names the certificate and key (PKCS #12); WINDOWS_SIGN_PASSWORD_FILE the file
# that holds its password.
set -euo pipefail
file=$1
if [[ ${file,,} == *.dll ]]; then
  signature=$(mktemp -u)
  if osslsigncode extract-signature -in "$file" -out "$signature" >/dev/null 2>&1; then
    rm -f "$signature"
    exit 0
  fi
fi
osslsigncode sign -pkcs12 "$WINDOWS_SIGN_PFX" -readpass "$WINDOWS_SIGN_PASSWORD_FILE" \
  -h sha256 -n Hyperbox -i https://hyperbox.email -t http://timestamp.digicert.com \
  -in "$file" -out "$file.signed" >/dev/null
mv -f "$file.signed" "$file"
