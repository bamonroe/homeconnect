"""Extract the longitudinal planner's logged inputs and outputs, one row per planner cycle (20 Hz),
into .work/plan/<route>--<seg>.npz, for replaying the planner offline (planner_replay).
Usage: python -m modeleval.planner_extract <workers> <route_hex8> [...]"""
import glob, os, sys
from multiprocessing import Pool
import numpy as np
from .logs import DATA, DONGLE, read_events

OUT = "/eval/.work/plan"
F = ("t v a vCruise standstill gas brake force lcs en pers mA mStop px pt aT stop src fcw vT aSP srcsp "
     "lead dRel vLead lat steerlat").split()
VT = [0., 1., 2., 3., 4., 5., 6., 7., 8., 9., 10.]  # plan speeds are resampled to these times

def one(p):
  b = os.path.basename(p)[len(DONGLE) + 1:]
  out = f"{OUT}/{b.split('--rlog')[0]}.npz"
  if os.path.exists(out): return
  st = dict.fromkeys(F, 0.0); snap = {}; rows = []; mv = []; sp = []; ac = []; delay = 0.0; pend = None
  for ev in read_events(p):
    w = ev.which()
    if w == "carState":
      c = ev.carState
      st.update(v=c.vEgo, a=c.aEgo, vCruise=c.vCruise, standstill=c.standstill, gas=c.gasPressed, brake=c.brakePressed)
    elif w == "controlsState":
      c = ev.controlsState
      st.update(force=c.forceDecel, lcs=c.longControlState.raw, lat=c.desiredCurvature)
    elif w == "selfdriveState":
      st.update(en=ev.selfdriveState.enabled, pers=ev.selfdriveState.personality.raw)
    elif w == "radarState":
      l = ev.radarState.leadOne
      st.update(lead=l.present, dRel=l.dRel, vLead=l.vLead)
    elif w == "carParams":
      delay = ev.carParams.longitudinalActuatorDelay
    elif w == "modelV2":
      m = ev.modelV2
      r = dict(st, t=ev.logMonoTime / 1e9, mA=m.action.desiredAcceleration, mStop=m.action.shouldStop)
      vs = np.zeros(len(VT))
      if len(m.position.x):
        r.update(px=m.position.x[-1], pt=m.position.t[-1]); vs = np.interp(VT, list(m.velocity.t), list(m.velocity.x))
      snap[ev.logMonoTime] = (r, vs)
      if len(snap) > 10: snap.pop(next(iter(snap)))
    elif w == "longitudinalPlan":
      l = ev.longitudinalPlan
      pend = None
      if l.modelMonoTime in snap:
        r, vs = snap[l.modelMonoTime]
        r.update(aT=l.aTarget, stop=l.shouldStop, src=l.longitudinalPlanSource.raw, fcw=l.fcw)
        pend = (r, vs, list(l.speeds), list(l.accels))
    elif w == "longitudinalPlanSP" and pend:
      s = ev.longitudinalPlanSP; r, vs, a, b = pend; pend = None
      r.update(vT=s.vTarget, aSP=s.aTarget, srcsp=s.longitudinalPlanSource.raw)
      if len(a) == 17 and len(b) == 17:
        rows.append([float(r[k]) for k in F]); mv.append(vs); sp.append(a); ac.append(b)
  if rows:
    np.savez_compressed(out, d=np.array(rows), f=np.array(F), mv=np.array(mv, np.float32),
                        speeds=np.array(sp), accels=np.array(ac), delay=delay)

if __name__ == "__main__":
  os.makedirs(OUT, exist_ok=True)
  want = set(sys.argv[2:])
  ps = [p for p in glob.glob(f"{DATA}/blobs/*/*/{DONGLE}_*--rlog.zst") if os.path.basename(p)[len(DONGLE) + 1:][:8] in want]
  # newest drives first, so partial results are already useful
  ps.sort(key=lambda p: os.path.basename(p), reverse=True)
  with Pool(int(sys.argv[1])) as pool:
    for _ in pool.imap_unordered(one, ps): pass
  print(len(ps), "segments")
