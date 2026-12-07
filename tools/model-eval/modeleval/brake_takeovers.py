"""Find driver brake takeovers while openpilot had longitudinal, and what the planner
was doing in the seconds before. Usage: python -m modeleval.brake_takeovers <first_route_hex> [last]
Prints one line per takeover above 2 m/s plus a CSV under .work/out/takeovers.csv.
"""
import collections, csv, glob, os, sys
from .logs import DATA, DONGLE, read_events

lo = int(sys.argv[1], 16) if len(sys.argv) > 1 else 0x232
hi = int(sys.argv[2], 16) if len(sys.argv) > 2 else 1 << 40

segs = collections.defaultdict(list)
for p in glob.glob(f"{DATA}/blobs/*/*/{DONGLE}_*--rlog.zst"):
  b = os.path.basename(p)[len(DONGLE) + 1:]
  ts, rid, seg, _ = b.split("--")
  if lo <= int(ts, 16) <= hi:
    segs[f"{ts}--{rid}"].append((int(seg), p))

rows = []
radar_unavail = set()
for route in sorted(segs):
  hist = collections.deque()  # (t, dict) last ~12 s
  st = dict(v=0, a=0, en=False, brake=False, gas=False, aT=0, src="", ss=False, mA=0, mS=False,
            lead=False, dRel=0, vLead=0, acc=0, vCruise=0, pers="")
  pending = []  # takeovers waiting for 8 s of aftermath
  for seg, p in sorted(segs[route]):
    for ev in read_events(p):
      w = ev.which()
      t = ev.logMonoTime / 1e9
      if w == "carParams":
        if ev.carParams.radarUnavailable: radar_unavail.add(route)
        continue
      if w == "carState":
        cs = ev.carState
        st.update(v=cs.vEgo, a=cs.aEgo, brake=cs.brakePressed, gas=cs.gasPressed, vCruise=cs.vCruise)
      elif w == "selfdriveState":
        ss = ev.selfdriveState
        was = st["en"]
        st["en"] = ss.enabled
        st["pers"] = str(ss.personality)
        if was and not ss.enabled and st["brake"] and st["v"] > 2:
          pending.append(dict(route=route, seg=seg, t=t, hist=list(hist), snap=dict(st), after=[]))
      elif w == "longitudinalPlan":
        lp = ev.longitudinalPlan
        st.update(aT=lp.aTarget, src=str(lp.longitudinalPlanSource), ss=lp.shouldStop)
      elif w == "modelV2":
        m = ev.modelV2
        st.update(mA=m.action.desiredAcceleration, mS=m.action.shouldStop)
      elif w == "radarState":
        l = ev.radarState.leadOne
        st.update(lead=l.present, dRel=l.dRel, vLead=l.vLead)
      elif w == "carControl":
        st["acc"] = ev.carControl.actuators.accel
      else:
        continue
      if w == "carState":
        hist.append((t, dict(st)))
        while hist and t - hist[0][0] > 12: hist.popleft()
        for pd in pending: pd["after"].append((t, dict(st)))
        done = [pd for pd in pending if t - pd["t"] > 8]
        for pd in done:
          pending.remove(pd); rows.append(pd)
  rows.extend(pending)

def at(h, t0, dt):
  best = None
  for t, s in h:
    if t <= t0 + dt: best = s
  return best

out = []
for r in rows:
  t0, h, a = r["t"], r["hist"], r["after"]
  if not h: continue
  s0 = r["snap"]
  s3 = at(h, t0, -3) or s0
  s6 = at(h, t0, -6) or s0
  # was openpilot slowing (planned) in the 3 s before? min planned accel, min actual accel
  pre = [s for t, s in h if t0 - t <= 3]
  min_plan = min(s["aT"] for s in pre)
  min_model = min(s["mA"] for s in pre)
  min_actual_pre = min(s["a"] for s in pre)
  max_actual_pre = max(s["a"] for s in pre)
  driver_min_a = min((s["a"] for t, s in a if t - t0 <= 4), default=0)
  stopped = any(s["v"] < 0.3 for t, s in a)
  t_stop = next((t - t0 for t, s in a if s["v"] < 0.3), None)
  lead = s0["lead"]
  # required decel to stop for the lead: v^2/(2*(d-4)) if lead slow
  req = None
  if lead and s0["dRel"] > 4:
    dv = s0["v"] - max(s0["vLead"], 0)
    if dv > 0: req = dv * dv / (2 * (s0["dRel"] - 4))
  out.append(dict(route=r["route"], seg=r["seg"], mph=round(s0["v"] * 2.237, 1), mph_3s=round(s3["v"] * 2.237, 1),
                  mph_6s=round(s6["v"] * 2.237, 1),
                  plan_a=round(s0["aT"], 2), min_plan_3s=round(min_plan, 2), model_a=round(s0["mA"], 2), min_model_3s=round(min_model, 2),
                  src=s0["src"], should_stop=s0["ss"] or s0["mS"], act_a_pre_min=round(min_actual_pre, 2), act_a_pre_max=round(max_actual_pre, 2),
                  lead=lead, dRel=round(s0["dRel"], 1), vLead_mph=round(s0["vLead"] * 2.237, 1), req_decel=round(req, 2) if req else "",
                  driver_min_a=round(driver_min_a, 2), stopped=stopped, t_stop=round(t_stop, 1) if t_stop is not None else "",
                  cruise_mph=round(s0["vCruise"] * 0.6214), pers=s0["pers"]))

os.makedirs("/eval/.work/out", exist_ok=True)
with open("/eval/.work/out/takeovers.csv", "w", newline="") as f:
  if out:
    wr = csv.DictWriter(f, fieldnames=list(out[0])); wr.writeheader(); wr.writerows(out)
print("radarUnavailable routes:", len(radar_unavail), "of", len(segs))
for o in out:
  print(o)
