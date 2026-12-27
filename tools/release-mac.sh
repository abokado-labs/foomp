#!/bin/zsh
# Builds the Mac release: for Apple and Intel processors, signed, checked by
# Apple, with the files the app updates itself from. It publishes nothing.
#
# Needed once on this Mac:
#   - a "Developer ID Application" certificate in the keychain
#   - Xcode, signed in to the Apple account (Settings, Accounts). It sends the
#     app to Apple, so no separate password is needed
#   - the update key, ~/.tauri/foomp.key. Without it, installed copies cannot be
#     updated any more: keep a backup.
set -euo pipefail
cd "${0:h}/.."
key=${FOOMP_UPDATE_KEY:-$HOME/.tauri/foomp.key}
target=${CARGO_TARGET_DIR:-$PWD/target}
version=$(plutil -extract version raw src-tauri/tauri.conf.json)
download="https://abokadolabs.com/foomp"
identity=$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -1)
[[ -n $identity ]] || { echo "No Developer ID certificate in the keychain."; exit 1 }
[[ -f $key ]] || { echo "No update key at $key."; exit 1 }
notary=yes; [[ ${1:-} == --no-notarize ]] && notary=no

rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo tauri build --target universal-apple-darwin --bundles app --config "{\"bundle\":{\"macOS\":{\"signingIdentity\":\"$identity\"}}}"

out=$target/release-mac
app=$target/universal-apple-darwin/release/bundle/macos/Foomp.app
rm -rf "$out"; mkdir -p "$out"
if [[ $notary == yes ]]; then
  # Xcode only takes its own kind of archive, so the app is wrapped in one.
  work=$(mktemp -d); wrap=$work/Foomp.xcarchive; team=${${identity##*\(}%\)}
  mkdir -p "$wrap/Products/Applications"
  ditto "$app" "$wrap/Products/Applications/Foomp.app"
  python3 - "$work" "$version" "$team" <<'P'
import datetime, plistlib, sys
work, version, team = sys.argv[1:]
app = {"ApplicationPath": "Applications/Foomp.app", "Architectures": ["arm64", "x86_64"], "CFBundleIdentifier": "app.foomp.desktop",
       "CFBundleShortVersionString": version, "CFBundleVersion": version, "SigningIdentity": "Developer ID Application", "Team": team}
with open(work + "/Foomp.xcarchive/Info.plist", "wb") as f:
    plistlib.dump({"ArchiveVersion": 2, "CreationDate": datetime.datetime.now(), "Name": "Foomp", "SchemeName": "Foomp", "ApplicationProperties": app}, f)
with open(work + "/options.plist", "wb") as f:
    plistlib.dump({"method": "developer-id", "destination": "upload", "signingStyle": "automatic", "teamID": team}, f)
P
  xcodebuild -exportArchive -archivePath "$wrap" -exportOptionsPlist "$work/options.plist" -exportPath "$work/export" -allowProvisioningUpdates > "$work/log" 2>&1 || { tail -20 "$work/log"; exit 1 }
  echo "Waiting for Apple."
  for try in {1..40}; do
    xcodebuild -exportNotarizedApp -archivePath "$wrap" -exportPath "$work/done" > "$work/log" 2>&1 && break
    [[ $try == 40 ]] && { tail -20 "$work/log"; exit 1 }
    sleep 20
  done
  app=$work/done/Foomp.app
  xcrun stapler validate "$app"
fi

archive=Foomp_${version}_universal.app.tar.gz
COPYFILE_DISABLE=1 tar -czf "$out/$archive" -C "${app:h}" Foomp.app
cargo tauri signer sign -f "$key" -p "" "$out/$archive" > /dev/null
python3 - "$version" "$download/$archive" "$out/$archive.sig" > "$out/latest.json" <<'P'
import json, sys
version, url, signature = sys.argv[1:]
one = {"signature": open(signature).read().strip(), "url": url}
print(json.dumps({"version": version, "platforms": {"darwin-aarch64": one, "darwin-x86_64": one}}, indent=2))
P

# A zip, because Xcode has Apple check the app but not a disk image.
ditto -c -k --keepParent "$app" "$out/Foomp_${version}_mac.zip"

codesign --verify --deep --strict "$app"
lipo -archs "$app/Contents/MacOS/foomp"
if [[ $notary == yes ]]; then spctl -a -vv "$app"; fi
ls -lh "$out"
echo "To publish: copy these to foomp/ in abokadolabs-site and follow its CLAUDE.md. latest.json goes live last."
