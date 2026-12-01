"""Offline test of the deleter-logs-last patch: video goes before any log.

Loads a patched copy of sunnypilot's openpilot/system/loggerd/deleter.py (path in DELETER_PY)
with the openpilot modules it imports replaced by small stubs, then drives deleter_thread
against a fake log root with free space forced low. Run by scripts/device-patch.sh test.
"""
import importlib.util
import os
import sys
import tempfile
import threading
import time
import types


def _stub(name, **attrs):
    mod = types.ModuleType(name)
    mod.__dict__.update(attrs)
    sys.modules[name] = mod
    return mod


ROOT = tempfile.mkdtemp()
STATE = {"low": True}


class Paths:
    @staticmethod
    def log_root():
        return ROOT

    @staticmethod
    def log_root_external():
        return os.path.join(ROOT, "_no_external")


class _Log:
    def __getattr__(self, _):
        return lambda *a, **k: None


for pkg in ("openpilot", "openpilot.system", "openpilot.system.hardware", "openpilot.common",
            "openpilot.common.hardware", "openpilot.system.loggerd"):
    _stub(pkg)
# Paths moved from openpilot.system.hardware.hw to openpilot.common.hardware.hw in v2026.003.
_stub("openpilot.system.hardware.hw", Paths=Paths)
_stub("openpilot.common.hardware.hw", Paths=Paths)
_stub("openpilot.common.swaglog", cloudlog=_Log())
_stub("openpilot.system.loggerd.config",
      get_available_bytes=lambda default, path_type="internal": 0 if STATE["low"] else default,
      get_available_percent=lambda default, path_type="internal": 0 if STATE["low"] else default)
_stub("openpilot.system.loggerd.uploader",
      listdir_by_creation=lambda d: sorted(x for x in os.listdir(d) if not x.startswith("_")))
_stub("openpilot.system.loggerd.xattr_cache", getxattr=lambda path, name: None)

spec = importlib.util.spec_from_file_location("deleter", os.environ["DELETER_PY"])
deleter = importlib.util.module_from_spec(spec)
spec.loader.exec_module(deleter)

VIDEO = ("fcamera.hevc", "ecamera.hevc", "dcamera.hevc", "qcamera.ts")
LOGS = ("rlog.zst", "qlog.zst")


def make_segment(name, files, lock=False):
    os.makedirs(os.path.join(ROOT, name))
    for f in files + ((files[0] + ".lock",) if lock else ()):
        open(os.path.join(ROOT, name, f), "w").close()


def present():
    return {d: sorted(os.listdir(os.path.join(ROOT, d)))
            for d in os.listdir(ROOT) if not d.startswith("_")}


def run_steps(n):
    """Run the deleter until it has made n deletions (each pass deletes one thing)."""
    before = [present()]
    ev = threading.Event()
    orig_wait = ev.wait

    def counting_wait(t):
        before.append(present())
        if len(before) > n:
            ev.set()
        return orig_wait(0)
    ev.wait = counting_wait
    deleter.deleter_thread(ev)
    return before


def main():
    make_segment("2026-11-30--10-00-00--0", VIDEO + LOGS)
    make_segment("2026-11-30--10-00-00--1", VIDEO + LOGS)
    make_segment("2026-11-30--10-00-00--2", VIDEO + LOGS, lock=True)   # still recording
    steps = run_steps(5)

    s1 = steps[1]
    assert s1["2026-11-30--10-00-00--0"] == ["qcamera.ts", "qlog.zst", "rlog.zst"], s1
    assert len(s1["2026-11-30--10-00-00--1"]) == 6, "only the oldest segment loses video first"
    s2 = steps[2]
    assert s2["2026-11-30--10-00-00--1"] == ["qcamera.ts", "qlog.zst", "rlog.zst"], s2
    s3, s4 = steps[3], steps[4]
    assert s3["2026-11-30--10-00-00--0"] == ["qlog.zst", "rlog.zst"], s3
    assert s4["2026-11-30--10-00-00--1"] == ["qlog.zst", "rlog.zst"], s4
    s5 = steps[5]
    assert "2026-11-30--10-00-00--0" not in s5, "logs go only after every unlocked video is gone"
    assert "2026-11-30--10-00-00--1" in s5
    assert len(s5["2026-11-30--10-00-00--2"]) == 7, "a recording segment is never touched"

    # deleter_step (upstream's newer, test-only entry point) is left stock: it removes a
    # whole segment directory, so the patch must not have changed it.
    if hasattr(deleter, "deleter_step"):
        out_of_space, path = deleter.deleter_step()
        assert out_of_space and path and path.endswith("2026-11-30--10-00-00--1"), path
    print("ok: video deleted oldest-first (full streams, then qcamera), logs last, locked segment kept")


if __name__ == "__main__":
    t = time.monotonic()
    main()
    print(f"{time.monotonic() - t:.2f}s")
