"""Read comma rlogs/qlogs from the homeconnect blob store (read-only)."""
import glob, hashlib, os
import zstandard
from openpilot.cereal import log as capnp_log

DATA = os.environ.get("HC_DATA", "/storage/homeconnect")
DONGLE = os.environ.get("HC_DONGLE", "296b3ca364aef806")


def blob_path(route, seg, name):
  """route like '00000237--b04ea0e4e2'; sharded by sha256(key)[:2]/[2:4]."""
  key = f"{DONGLE}_{route}--{seg}--{name}"
  h = hashlib.sha256(key.encode()).hexdigest()
  return os.path.join(DATA, "blobs", h[:2], h[2:4], key)


def decompress(path):
  raw = open(path, "rb").read()
  if path.endswith(".zst"):
    out = bytearray()
    try:
      with zstandard.ZstdDecompressor().stream_reader(raw) as r:
        while chunk := r.read(1 << 22):
          out += chunk
    except zstandard.ZstdError:
      pass  # truncated last frame: keep what decoded
    return bytes(out)
  if path.endswith(".bz2"):
    import bz2
    return bz2.decompress(raw)
  return raw


def read_events(path):
  data = decompress(path)
  try:
    for ev in capnp_log.Event.read_multiple_bytes(data):
      yield ev
  except Exception:
    return  # truncated tail
