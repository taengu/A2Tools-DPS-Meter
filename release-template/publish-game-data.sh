#!/usr/bin/env bash
# Publish the game data in src/data as it is now, without a meter release
# (src-tauri/src/game_data.rs; meters 2.1.25 on take it).
#   bash release-template/publish-game-data.sh [--min-meter X] [--serial N]
# Builds and signs the set with the update key (tools/publish-game-data.mjs,
# ~/.a2tools-update-key), bumps src/data/data_version.json and latest-v2.json
# in the repository, checks that the live manifest is the repository's but for
# dataSerial, then uploads (needs ~/.a2tools-cfat and ../release-plugins/
# r2-put.sh, as upload.sh): the files, the set's index, the newest index, and
# the manifest last, so no meter is pointed at anything not yet up.
# Commit src/data, src/data/data_version.json and latest-v2.json afterwards.
# Stop it with release-template/stop-publish.sh, as a release.
set -euo pipefail
rm -f "$HOME/.a2tools-publish-stop"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export CFAT="${CFAT:-$(cat ~/.a2tools-cfat)}"
PROXY="${A2T_PROXY:-$(cat ~/.a2tools-proxy 2>/dev/null || true)}"
if [ -n "${HTTPS_PROXY:-}${PROXY}" ]; then
  export HTTPS_PROXY="${HTTPS_PROXY:-$PROXY}" HTTP_PROXY="${HTTP_PROXY:-${HTTPS_PROXY:-$PROXY}}"
  export https_proxy="${https_proxy:-$HTTPS_PROXY}" http_proxy="${http_proxy:-$HTTP_PROXY}"
  export NO_PROXY="${NO_PROXY:+$NO_PROXY,}.r2.cloudflarestorage.com,r2.cloudflarestorage.com"
  export no_proxy="$NO_PROXY"
fi
[ -f "$ROOT/release-plugins/r2-put.sh" ] || { echo "no release-plugins/r2-put.sh: not uploading" >&2; exit 1; }

# The live manifest must be the repository's (bar dataSerial): otherwise the
# set's manifest would undo, or announce early, a meter release.
LIVE="$(mktemp)"
curl -fsS --connect-timeout 15 --max-time 60 "https://cdn.a2tools.app/latest-v2.json?nocache=$RANDOM" -o "$LIVE"
python - "$LIVE" "$(cygpath -w "$ROOT/latest-v2.json" 2>/dev/null || echo "$ROOT/latest-v2.json")" <<'PY'
import json, sys
live, repo = (json.load(open(p, encoding="utf-8")) for p in sys.argv[1:3])
for m in (live, repo):
    m.pop("dataSerial", None)
if live != repo:
    keys = sorted(k for k in set(live) | set(repo) if live.get(k) != repo.get(k))
    sys.exit(f"latest-v2.json differs from the live manifest ({', '.join(keys)}): pull or publish the release first")
print("live manifest matches the repository's")
PY

OUT_LINE="$(node "$ROOT/tools/publish-game-data.mjs" --bump-repo "$@" | tee /dev/stderr | grep '^OUT=')"
DIR="${OUT_LINE#OUT=}"
S="$(python -c "import json,sys;print(json.load(open(sys.argv[1]))['serial'])" "$DIR/data/index.json")"
cd "$DIR"
source "$ROOT/release-plugins/r2-put.sh"

r2_index data/
# Files are named by their hash and never change: cached for good.
for f in data/files/*.gz; do
  put_bg "$f" "$f" application/gzip "public, max-age=31536000, immutable"
done
wait_puts
put "data/$S/index.json.sig" "data/$S/index.json.sig" text/plain "public, max-age=31536000, immutable"
put "data/$S/index.json" "data/$S/index.json" application/json "public, max-age=31536000, immutable"
put data/index.json.sig data/index.json.sig text/plain no-cache
put data/index.json data/index.json application/json no-cache
# The manifest's signature, then the manifest: meters act on dataSerial.
put latest-v2.json.sig latest-v2.json.sig text/plain no-cache
put latest-v2.json latest-v2.json application/json no-cache
echo "game data $S published; commit src/data, src/data/data_version.json and latest-v2.json"
