#!/bin/bash
# Turn a CI-built app ZIP from this run into a stapled, independently verified download.
set -euo pipefail
umask 077
input=$1
app_name=$2
bundle_id=$3
output=$4
shift 4
mkdir -p "$(dirname "$output")"
work=$(mktemp -d "$RUNNER_TEMP/notarize.XXXXXXXX")
keychain="$work/signing.keychain-db"
trap 'security delete-keychain "$keychain" >/dev/null 2>&1 || true; rm -rf "$work"' EXIT
ditto -x -k "$input" "$work/input"
app="$work/input/$app_name.app"
plist="$app/Contents/Info.plist"
test "$(plutil -extract CFBundleIdentifier raw "$plist")" = "$bundle_id"
executable=$(plutil -extract CFBundleExecutable raw "$plist")
actual_archs=$(lipo -archs "$app/Contents/MacOS/$executable" | xargs -n1 | LC_ALL=C sort)
expected_archs=$(printf '%s\n' "$@" | LC_ALL=C sort)
if [[ "$actual_archs" != "$expected_archs" ]]; then
    echo "Unexpected architectures in $app_name: $actual_archs" >&2
    exit 1
fi

keychain_password=$(openssl rand -hex 32)
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 3600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
printf '%s' "${MAC_CERTIFICATE_P12:?}" | base64 -D > "$work/identity.p12"
security import "$work/identity.p12" -k "$keychain" -P "${MAC_CERTIFICATE_PASSWORD:?}" -T /usr/bin/codesign
rm "$work/identity.p12"
security import "$(dirname "$0")/developer-id-g2.pem" -k "$keychain"
security set-key-partition-list -S apple-tool:,apple: -s -k "$keychain_password" "$keychain" >/dev/null
security list-keychains -d user -s "$keychain" "$HOME/Library/Keychains/login.keychain-db"
identity=$(security find-identity -v -p codesigning "$keychain" |
    awk -v team="(${MAC_TEAM_ID:?})\"" '/"Developer ID Application: / && index($0, team) {print $2}')
[[ "$identity" =~ ^[0-9A-Fa-f]{40}$ ]] || { echo 'Expected exactly one Developer ID Application identity for this team.' >&2; exit 1; }

codesign --force --options runtime --timestamp --entitlements "$(dirname "$0")/bluesnap.entitlements" --sign "$identity" "$app"
codesign --verify --deep --strict "$app"
ditto -c -k --keepParent "$app" "$work/submit.zip"
xcrun notarytool store-credentials signing --keychain "$keychain" \
    --apple-id "${MAC_NOTARY_APPLE_ID:?}" --team-id "$MAC_TEAM_ID" --password "${MAC_NOTARY_APP_PASSWORD:?}"
auth=(--keychain-profile signing --keychain "$keychain")
xcrun notarytool submit "$work/submit.zip" "${auth[@]}" --wait --timeout 30m --output-format json > "$work/result.json"
status=$(plutil -extract status raw "$work/result.json")
submission=$(plutil -extract id raw "$work/result.json")
echo "Apple notarization $submission returned $status."
if [[ "$status" != Accepted ]]; then
    xcrun notarytool log "$submission" "${auth[@]}"
    exit 1
fi
xcrun stapler staple "$app"
ditto -c -k --keepParent "$app" "$output"
ditto -x -k "$output" "$work/verify"
verified="$work/verify/$app_name.app"
codesign --verify --deep --strict "$verified"
xcrun stapler validate "$verified"
spctl --assess --type execute --verbose=2 "$verified"
