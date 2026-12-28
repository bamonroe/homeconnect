"""Offline test of the hold-set-speed patch: the model's idle request no longer caps speed below the set speed,
and everything that slows the car still does.

Loads a patched copy of sunnypilot's longitudinal_planner.py (path in PLANNER_PY) with the openpilot modules it
imports replaced by small stubs, and drives LongitudinalPlanner.update. Run by scripts/device-patch.sh test.
"""
import importlib.util
import os
import sys
import types
from types import SimpleNamespace as NS

import numpy as np

DT = 0.05


def _stub(name, **attrs):
    mod = types.ModuleType(name)
    mod.__dict__.update(attrs)
    sys.modules[name] = mod
    parent, _, child = name.rpartition(".")
    if parent:
        if parent not in sys.modules:
            _stub(parent)
        setattr(sys.modules[parent], child, mod)
    return mod


class Filter:  # openpilot.common.filter_simple.FirstOrderFilter
    def __init__(self, x0, rc, dt, initialized=True):
        self.x, self.alpha, self.initialized = x0, dt / (rc + dt), initialized

    def update(self, x):
        self.x = (1 - self.alpha) * self.x + self.alpha * x if self.initialized else x
        self.initialized = True
        return self.x


MPC = NS(accel=2.0)  # what the lead MPC asks for


class Mpc:
    def __init__(self, dt):
        self.crash_cnt, self.solve_time, self.source = 0, 0, 1

    def set_weights(self, *a, **k): pass
    def set_cur_state(self, *a): pass

    def update(self, *a, **k):
        self.v_solution = self.a_solution = np.zeros(17)
        self.j_solution = np.zeros(16)
        self.source = 1


class PlannerSP:
    def __init__(self, *a): pass
    def update(self, sm): pass
    def update_targets(self, sm, v, a, v_cruise): return v_cruise, a


LIB = "openpilot.selfdrive.controls.lib"
_stub("openpilot.cereal.messaging")
_stub("opendbc.car.interfaces", ACCEL_MIN=-3.5, ACCEL_MAX=2.0)
_stub("openpilot.common.constants", CV=NS(KPH_TO_MS=1 / 3.6))
_stub("openpilot.common.filter_simple", FirstOrderFilter=Filter)
_stub("openpilot.common.realtime", DT_MDL=DT)
_stub("openpilot.common.swaglog", cloudlog=NS(info=lambda *a: None))
_stub("openpilot.selfdrive.modeld.constants", ModelConstants=NS(T_IDXS=[10 * (i / 32) ** 2 for i in range(33)]))
_stub(f"{LIB}.accel_boost", AccelBoost=lambda: NS(update=lambda sm, a, c: a, reset=lambda: None))
_stub(f"{LIB}.curve_speed", CurveSpeed=lambda dt: NS(update=lambda *a: 0.0, reset=lambda: None))
_stub(f"{LIB}.longcontrol", LongCtrlState=NS(off=0))
_stub(f"{LIB}.longitudinal_mpc_lib.long_mpc", LongitudinalMpc=Mpc, LongitudinalPlanSource=NS(cruise=0, e2e=4),
      T_IDXS=np.arange(17.0))
_stub(f"{LIB}.drive_helpers", CONTROL_N=17, get_accel_from_plan=lambda *a, **k: MPC.accel,
      should_stop=lambda v, a: bool(v < 0.3 and a < 0.1),
      smooth_value=lambda x, p, tau, dt: (1 - np.exp(-dt / tau)) * x + np.exp(-dt / tau) * p)
_stub("openpilot.selfdrive.car.cruise", V_CRUISE_MAX=145, V_CRUISE_UNSET=255)
_stub("openpilot.sunnypilot.selfdrive.controls.lib.longitudinal_planner", LongitudinalPlannerSP=PlannerSP)

spec = importlib.util.spec_from_file_location("planner", os.environ["PLANNER_PY"])
planner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(planner)
MPH = 1 / 2.23694


def make():
    MPC.accel = 2.0
    return planner.LongitudinalPlanner(NS(openpilotLongitudinalControl=True, longitudinalActuatorDelay=0.5), None)


# personality is a capnp enum on the device: it has .raw, and int() on it raises (that crashed plannerd once)
def step(p, v=42 * MPH, vset=55 * MPH, model=0.0, plan=None, stop=False, on=True, a=0.0, personality=1):
    plan = [v] * 33 if plan is None else plan
    p.update({"carState": NS(vEgo=v, aEgo=a, vCruise=vset * 3.6, standstill=False),
              "selfdriveState": NS(personality=NS(raw=personality), enabled=on),
              "controlsState": NS(forceDecel=False, longControlState=1 if on else 0),
              "radarState": None, "vehicleParameters": NS(roll=0.0),
              "modelV2": NS(action=NS(desiredAcceleration=model, shouldStop=stop),
                            position=NS(x=[0, 10 * v], t=[0, 10]), velocity=NS(x=plan))})
    return float(p.output_a_target)


def settle(p, n=200, **k):
    for _ in range(n):
        out = step(p, **k)
    return out


def drive(personality, secs, v=42 * MPH):
    p, vs, out = make(), [v], []
    for _ in range(int(secs / DT)):
        out.append(step(p, v=vs[-1], personality=personality))
        vs.append(vs[-1] + out[-1] * DT)
    return np.array(vs), np.array(out)


def test_reaches_set_speed():
    """The stall seen on the road: 42 mph with cruise at 55, clear road, model asking for ~0."""
    for personality, secs in ((0, 30), (1, 40), (2, 55)):
        v, out = drive(personality, secs)
        assert v[-1] > 54 * MPH, (personality, v[-1] / MPH)
        assert v.max() <= 55 * MPH, (personality, v.max() / MPH)
        assert max(abs(np.diff(out))) / DT < 1.0, "comes in gently"


def test_profiles_differ():
    peak = [drive(p, 30)[1].max() for p in (0, 1, 2)]
    assert np.allclose(peak, planner.HOLD_ACCEL, atol=0.01), peak
    assert peak[0] > peak[1] > peak[2]


def test_eases_off_near_the_set_speed():
    for personality in (0, 1, 2):
        v, out = drive(personality, 60)
        at = lambda below: out[np.argmax(v[:-1] >= (55 - below) * MPH)]
        assert out.max() > at(4) > at(2) > at(1), personality
        assert at(2) < 0.4 * planner.HOLD_ACCEL[personality], personality


def test_model_braking_passes_through_at_once():
    p = make()
    assert settle(p) > 0.33
    assert step(p, model=-0.8) == -0.8
    assert p.hold_set_speed.gate == 0.0


def test_model_stop_passes_through_at_once():
    p = make()
    settle(p)
    assert step(p, model=0.0, stop=True) <= 0.0
    assert p.output_should_stop


def test_planned_slowdown_releases_before_braking():
    """The model still asks for ~0 but its 10 s plan slows: the push fades out within ~2 s."""
    p, v = make(), 42 * MPH
    settle(p)
    assert settle(p, n=40, plan=list(np.linspace(v, v - 5, 33))) < 0.05


def test_gentle_slowing_is_kept():
    p = make()
    assert abs(settle(p, model=-0.29) + 0.29) < 0.06


def test_city_speed_is_stock():
    p = make()
    assert abs(settle(p, v=30 * MPH, vset=45 * MPH, model=0.02) - 0.02) < 1e-9


def test_lead_and_cruise_still_limit():
    p = make()
    settle(p)
    MPC.accel = -1.5
    assert step(p) == -1.5
    p = make()
    assert settle(p, v=55 * MPH) < 0.05, "no push past the set speed"


def test_never_lowers_and_resets():
    p = make()
    assert abs(settle(p, model=1.2, v=40 * MPH, vset=70 * MPH) - 1.2) < 1e-9
    settle(p)
    step(p, on=False)
    assert p.hold_set_speed.gate <= planner.HOLD_RISE * DT + 1e-9


def test_empty_model_is_stock():
    p = make()
    assert settle(p, plan=[]) == 0.0


if __name__ == "__main__":
    tests = [f for n, f in sorted(globals().items()) if n.startswith("test_")]
    for f in tests:
        f()
        print("ok", f.__name__)
    print(len(tests), "passed")
