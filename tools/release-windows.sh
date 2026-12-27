#!/bin/zsh
# Signs the Windows installer from a build on GitHub for the app's own updates,
# and adds it to the feed that release-mac.sh made. Publishes nothing.
#   ./tools/release-windows.sh Foomp_1.2.3_x64-setup.exe path/to/latest.json
# This is the updater's signature, with the same key as on the Mac. It is not a
# Windows certificate, so the browser download is still from an unknown publisher.
set -euo pipefail
setup=$1; feed=$2
key=${FOOMP_UPDATE_KEY:-$HOME/.tauri/foomp.key}
download=https://abokadolabs.com/foomp
[[ -f $key ]] || { echo "No update key at $key"; exit 1 }
cargo tauri signer sign -f "$key" -p "" "$setup" > /dev/null
python3 - "$feed" "$setup.sig" "$download/${setup:t}" <<'P'
import json, sys
feed, signature, url = sys.argv[1:]
data = json.load(open(feed))
if f"_{data['version']}_" not in url:
    sys.exit(f"The feed is for {data['version']}, not for {url}")
data["platforms"]["windows-x86_64"] = {"signature": open(signature).read().strip(), "url": url}
json.dump(data, open(feed, "w"), indent=2)
P
rm "$setup.sig"
echo "Added to $feed"
