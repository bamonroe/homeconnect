#!/usr/bin/env bash
# Offline checks for homeconnect's patches to the sunnypilot checkout on the comma.
# Applying, reverting and checking status on the device go through homeconnect itself
# (Settings → Device → Device patches, or GET/POST /v1/devices/{d}/patches), which also
# re-checks every patch each time the comma connects, so an update that wipes one shows up.
#
# Each patch is `git apply` input against the repo root on the device (/data/openpilot),
# written for the sunnypilot commit whose stock file is pinned under device/patches/base/.
#
# Usage: scripts/device-patch.sh test [patch-name]    (default: deleter-logs-last)
#   Applies the patch to the pinned stock file, checks it reverses cleanly (that is how
#   homeconnect detects "applied"), and runs the patch's offline test in a python container.
#   Changes nothing on the device.
#
# Porting to a new sunnypilot release: put the new stock file under device/patches/base/<commit>/,
# point `base` below at it, re-make the patch against it, and run this test.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
cmd="${1:?usage: device-patch.sh test [patch]}"
name="${2:-deleter-logs-last}"
patch="$here/device/patches/$name.patch"
[ -f "$patch" ] || { echo "no patch $patch" >&2; exit 1; }

case "$name" in
  deleter-logs-last)
    base="$here/device/patches/base/2ee18a8"
    target="openpilot/system/loggerd/deleter.py"
    test="test_deleter_patch.py"; var=DELETER_PY; deps="" ;;
  hold-set-speed)
    base="$here/device/patches/base/42be489"
    target="openpilot/selfdrive/controls/lib/longitudinal_planner.py"
    test="test_hold_set_speed_patch.py"; var=PLANNER_PY; deps="numpy" ;;
  *) echo "unknown patch $name" >&2; exit 1 ;;
esac

case "$cmd" in
  test)
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/$(dirname "$target")"
    cp "$base/$target" "$tmp/$target"
    (cd "$tmp" && git init -q && git apply --check "$patch" && git apply "$patch" \
      && git apply --reverse --check "$patch") \
      || { echo "$name: does not apply to the pinned stock file" >&2; exit 1; }
    echo "$name: applies and reverses cleanly"
    docker run --rm -v "$tmp/$target:/d/patched.py:ro" -v "$here/device/tests:/t:ro" -e "$var=/d/patched.py" \
      python:3.12-slim sh -c "${deps:+pip install -q --root-user-action=ignore --disable-pip-version-check $deps && }python /t/$test" ;;
  *) echo "unknown command $cmd" >&2; exit 1 ;;
esac
