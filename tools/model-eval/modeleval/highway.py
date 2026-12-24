"""Extract highway steering + cruise signals from rlogs into .work/hw/<route>--<seg>.npz (20 Hz).
Usage: python -m modeleval.highway <every_nth_segment> <route_hex> [...]   (cached; report with highway_report)
"""
import glob, os, sys
from multiprocessing import Pool
import numpy as np
from .logs import DATA, DONGLE, read_events

OUT = "/eval/.work/hw"
F = ("t v a cruise en lat gas brake press blink ang tq cd c lane_l lane_r pl pr src srcsp aT mA lead dRel vLead pers "
     "tq_out tq_i tq_p tq_f la_des la_act delay ltf ltfric vT scc roll acc p10").split()

def one(p):
  b = os.path.basename(p)[len(DONGLE) + 1:]
  out = f"{OUT}/{b.split('--rlog')[0]}.npz"
  if os.path.exists(out): return
  st = dict.fromkeys(F, 0.0); rows = []; n = 0
  for ev in read_events(p):
    w = ev.which()
    if w == "carState":
      c = ev.carState
      n += 1
      st.update(t=ev.logMonoTime / 1e9, v=c.vEgo, a=c.aEgo, cruise=c.vCruise / 3.6, gas=c.gasPressed, brake=c.brakePressed,
                press=c.steeringPressed, blink=c.leftBlinker or c.rightBlinker, ang=c.steeringAngleDeg, tq=c.steeringTorque)
      if n % 5 == 0: rows.append([float(st[k]) for k in F])
    elif w == "selfdriveState":
      st.update(en=ev.selfdriveState.enabled, pers=ev.selfdriveState.personality.raw)
    elif w == "carControl":
      st.update(lat=ev.carControl.latActive, acc=ev.carControl.actuators.accel)
    elif w == "controlsState":
      c = ev.controlsState
      st.update(cd=c.desiredCurvature, c=c.curvature)
      if c.lateralControlState.which() == "torqueState":
        s = c.lateralControlState.torqueState
        st.update(tq_out=s.output, tq_i=s.i, tq_p=s.p, tq_f=s.f, la_des=s.desiredLateralAccel, la_act=s.actualLateralAccel)
    elif w == "modelV2":
      m = ev.modelV2
      if len(m.laneLines) == 4 and len(m.laneLines[1].y):
        st.update(lane_l=m.laneLines[1].y[0], lane_r=m.laneLines[2].y[0], pl=m.laneLineProbs[1], pr=m.laneLineProbs[2])
      st.update(mA=m.action.desiredAcceleration)
      if len(m.position.x): st.update(p10=m.position.x[-1] / m.position.t[-1])
    elif w == "longitudinalPlan":
      st.update(aT=ev.longitudinalPlan.aTarget, src=ev.longitudinalPlan.longitudinalPlanSource.raw)
    elif w == "longitudinalPlanSP":
      s = ev.longitudinalPlanSP
      st.update(srcsp=s.longitudinalPlanSource.raw, vT=s.vTarget, scc=s.smartCruiseControl.vision.active)
    elif w == "radarState":
      l = ev.radarState.leadOne
      st.update(lead=l.present, dRel=l.dRel, vLead=l.vLead)
    elif w in ("lateralDelay", "liveDelay"):
      st["delay"] = getattr(ev, w).lateralDelay
    elif w in ("liveTorqueParameters", "lateralTorqueParameters"):
      s = getattr(ev, w)
      for k in ("latAccelFactorFiltered", "latAccelFactor"):
        if hasattr(s, k): st["ltf"] = getattr(s, k); break
      for k in ("frictionCoefficientFiltered", "frictionCoefficient", "friction"):
        if hasattr(s, k): st["ltfric"] = getattr(s, k); break
    elif w in ("vehicleParameters", "liveParameters"):
      st["roll"] = getattr(ev, w).roll
  if rows: np.savez_compressed(out, d=np.array(rows, np.float32), t=np.array([r[0] for r in rows]), f=np.array(F))

if __name__ == "__main__":
  os.makedirs(OUT, exist_ok=True)
  nth, want = int(sys.argv[1]), set(sys.argv[2:])
  ps = []
  for p in glob.glob(f"{DATA}/blobs/*/*/{DONGLE}_*--rlog.zst"):
    r, _, s, _ = os.path.basename(p)[len(DONGLE) + 1:].split("--")
    if r in want and int(s) % nth == 0: ps.append(p)
  with Pool(14) as pool:
    for _ in pool.imap_unordered(one, ps): pass
  print(len(ps), "segments")
