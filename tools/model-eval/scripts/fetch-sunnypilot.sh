#!/bin/sh
# Shallow-clone the sunnypilot release tree the comma runs (v2026.003.000,
# branch staging) into .work/sunnypilot; it is bind-mounted read-only at /sp.
set -eu
COMMIT=${SP_COMMIT:-2ee18a82ba7e39c1da633927fefd304e6cdc281c}
DEST="$(dirname "$0")/../.work/sunnypilot"
if [ -d "$DEST/.git" ] && [ "$(git -C "$DEST" rev-parse HEAD)" = "$COMMIT" ]; then echo "have $COMMIT"; exit 0; fi
mkdir -p "$DEST"
git -C "$DEST" init -q
git -C "$DEST" remote add origin https://github.com/sunnypilot/openpilot.git 2>/dev/null || true
git -C "$DEST" fetch -q --depth 1 origin "$COMMIT"
git -C "$DEST" checkout -q FETCH_HEAD
echo "checked out $COMMIT"
