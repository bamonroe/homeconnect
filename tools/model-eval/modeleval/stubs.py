"""Stand-ins for the native on-device IPC modules (msgq/visionipc are aarch64
Cython builds in the release tree) so modeld_v2's pure-Python ModelState can be
imported on a PC. Nothing here is on the model's compute path."""
import sys, types


class _Any:
  def __init__(self, *a, **k): pass
  def __getattr__(self, name): return _Any()
  def __call__(self, *a, **k): return _Any()


def _mod(name, **attrs):
  m = types.ModuleType(name)
  m.__dict__.update(attrs)
  m.__getattr__ = lambda attr: _Any  # any other symbol: an inert class
  sys.modules[name] = m
  return m


def install():
  if "msgq" in sys.modules and getattr(sys.modules["msgq"], "_stub", False):
    return
  import openpilot.cereal as cereal
  _mod("msgq", _stub=True)
  _mod("msgq.visionipc", VisionIpcClient=_Any, VisionBuf=object, VisionStreamType=_Any)
  cereal.messaging = _mod("openpilot.cereal.messaging", PubMaster=_Any, SubMaster=_Any, new_message=_Any, log_from_bytes=_Any)
  cereal.visionipc = _mod("openpilot.cereal.visionipc", VisionStreamType=_Any)
  _mod("opendbc.car.car_helpers", get_demo_car_params=_Any)
  _mod("openpilot.common.params", Params=FakeParams)


# Device params that modeld_v2 reads (values read from the comma, 2026-12-05).
DEVICE_PARAMS = {"CameraOffset": 0.0, "Blendful": True, "PlanplusControl": 1.0, "LagdToggle": True,
                 "LagdValueCache": 0.17864660918712616}


class FakeParams:
  def __init__(self, *a, **k): pass
  def get(self, key, block=False, return_default=False, default=None): return DEVICE_PARAMS.get(key, default)
  def get_bool(self, key, block=False): return bool(DEVICE_PARAMS.get(key, False))
  def put(self, *a, **k): pass
  def put_bool(self, *a, **k): pass
  def remove(self, *a, **k): pass


def install_params():
  _mod("openpilot.common.params", Params=FakeParams)
