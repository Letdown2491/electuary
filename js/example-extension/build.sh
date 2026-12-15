#!/bin/sh
# Copy the library into the extension, after js/build.sh, and pack it all into
# web-ext-artifacts/electuary-example.zip too. Load the folder or the zip: see README.md.
set -eu
cd "$(dirname "$0")"
[ -f ../pkg/electuary.js ] || { echo "run js/build.sh first" >&2; exit 1; }
rm -rf pkg
mkdir pkg
cp -r ../pkg/electuary.js ../pkg/electuary_bg.wasm ../pkg/snippets pkg/

# A zip, for browsers that can't open the folder, such as Firefox installed as a Flatpak. It's
# rewritten in place rather than replaced, since a Flatpak keeps hold of the file it was given,
# and Reload would otherwise find nothing there.
mkdir -p web-ext-artifacts
python3 - <<'PY'
import os, zipfile
with zipfile.ZipFile("web-ext-artifacts/electuary-example.zip", "w", zipfile.ZIP_DEFLATED) as z:
    for top in ["manifest.json", "background.js", "popup.html", "popup.css", "popup.js", "icons", "fonts", "pkg"]:
        for root, _, files in os.walk(top) if os.path.isdir(top) else [("", [], [top])]:
            for f in files:
                z.write(os.path.join(root, f))
PY
echo "made web-ext-artifacts/electuary-example.zip"
