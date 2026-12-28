"""Replay a longitudinal_planner.py on logged inputs (planner_extract's cache). The real file runs; the lead MPC and
sunnypilot's speed targets are played back from the log, so stock must reproduce the logged aTarget."""
import collections, glob, importlib.util, os, sys, types
from types import SimpleNamespace as NS
import numpy as np

PLAN = "/eval/.work/plan"
VT = np.arange(11.)
CUR = NS()  # the row being replayed

class FakeMpc:
  def __init__(self, dt): self.crash_cnt = 0; self.solve_time = 0; self.source = 1
  def set_weights(self, *a, **k): pass
  def set_cur_state(self, *a): pass
  def update(self, *a, **k):
    self.v_solution, self.a_solution, self.j_solution = CUR.speeds, CUR.accels, np.zeros(16); self.source = 1

class FakeSP:
  def __init__(self, *a): self.output_a_target = 0.
  def update(self, sm): self.curve_speed = NS(update=lambda *a: 0.0, reset=lambda: None)  # curves: vision SCC, as on the car
  def update_targets(self, sm, v, a, vc): return CUR.vT, CUR.aSP

def load(path):
  from . import stubs
  stubs.install()
  from openpilot.selfdrive.modeld.constants import ModelConstants
  from openpilot.selfdrive.controls.lib.drive_helpers import CONTROL_N
  idx = np.array(ModelConstants.T_IDXS[:CONTROL_N])
  def mod(n, **k): m = types.ModuleType(n); m.__dict__.update(k); sys.modules[n] = m
  base = "openpilot.selfdrive.controls.lib"
  mod(f"{base}.longitudinal_mpc_lib.long_mpc", LongitudinalMpc=FakeMpc, LongitudinalPlanSource=NS(cruise=0, e2e=4), T_IDXS=idx)
  mod(f"{base}.longcontrol", LongCtrlState=NS(off=0))
  mod("openpilot.selfdrive.car.cruise", V_CRUISE_MAX=145, V_CRUISE_UNSET=255)
  mod("openpilot.sunnypilot.selfdrive.controls.lib.longitudinal_planner", LongitudinalPlannerSP=FakeSP)
  mod("openpilot.common.swaglog", cloudlog=NS(info=lambda *a: None))
  mod("opendbc.car.interfaces", ACCEL_MIN=-3.5, ACCEL_MAX=2.0)
  s = importlib.util.spec_from_file_location("planner_" + str(abs(hash(path))), path); m = importlib.util.module_from_spec(s)
  s.loader.exec_module(m)
  return m

def routes(lo=0, hi=1 << 32):
  R = collections.defaultdict(list)
  for p in glob.glob(f"{PLAN}/*.npz"):
    r, s = os.path.basename(p)[:-4].rsplit("--", 1)
    if lo <= int(r[:8], 16) <= hi: R[r].append((int(s), p))
  return {r: [p for _, p in sorted(x)] for r, x in sorted(R.items())}

def read(paths):
  Z = [np.load(p) for p in paths]
  f = {k: i for i, k in enumerate(Z[0]["f"])}
  return f, *(np.concatenate([z[k] for z in Z]) for k in ("d", "mv", "speeds", "accels")), float(Z[0]["delay"])

def replay(mod, f, d, mv, speeds, accels, delay):
  """Returns aTarget, source, shouldStop, hold gate (0 on stock) per row."""
  P = mod.LongitudinalPlanner(NS(openpilotLongitudinalControl=True, longitudinalActuatorDelay=delay), None)
  out = np.zeros((len(d), 4)); g = {k: d[:, i].tolist() for k, i in f.items()}
  for i in range(len(d)):
    CUR.speeds, CUR.accels, CUR.vT, CUR.aSP = speeds[i], accels[i], g["vT"][i], g["aSP"][i]
    sm = {"carState": NS(vEgo=g["v"][i], aEgo=g["a"][i], vCruise=g["vCruise"][i], standstill=g["standstill"][i] > 0),
          "selfdriveState": NS(personality=NS(raw=int(g["pers"][i])), enabled=g["en"][i] > 0),
          "controlsState": NS(forceDecel=g["force"][i] > 0, longControlState=int(g["lcs"][i])),
          "radarState": None, "vehicleParameters": NS(roll=0.0),
          "modelV2": NS(action=NS(desiredAcceleration=g["mA"][i], shouldStop=g["mStop"][i] > 0),
                        position=NS(x=[0.0, g["px"][i]], t=[0.0, g["pt"][i] or 10.0]), velocity=NS(x=mv[i].tolist(), t=VT))}
    P.update(sm)
    h = getattr(P, "hold_set_speed", None)
    out[i] = P.output_a_target, P.mpc.source, P.output_should_stop, h.gate if h else 0
  return out
