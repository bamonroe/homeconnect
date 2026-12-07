"""Per route: stops (from >=10 mph to standstill) and who did them; launches from standstill and peak accel.
Usage: python -m modeleval.stops_launches <first_route_hex>"""
import collections, glob, os, sys
from .logs import DATA, DONGLE, read_events
lo = int(sys.argv[1], 16)
segs = collections.defaultdict(list)
for p in glob.glob(f"{DATA}/blobs/*/*/{DONGLE}_*--rlog.zst"):
  ts, rid, seg, _ = os.path.basename(p)[len(DONGLE)+1:].split("--")
  if int(ts, 16) >= lo: segs[f"{ts}--{rid}"].append((int(seg), p))
stops = collections.Counter(); launches = collections.defaultdict(list); stopdecel = collections.defaultdict(list)
for route in sorted(segs):
  en = False; lead = False; v = 0; hist = collections.deque(); launch = None; pers = ""
  for seg, p in sorted(segs[route]):
    for ev in read_events(p):
      w = ev.which(); t = ev.logMonoTime/1e9
      if w == "selfdriveState": en = ev.selfdriveState.enabled; pers = str(ev.selfdriveState.personality); continue
      if w == "radarState": lead = ev.radarState.leadOne.present; continue
      if w != "carState": continue
      cs = ev.carState; v = cs.vEgo
      hist.append((t, v, cs.aEgo, en, cs.brakePressed, lead))
      while t - hist[0][0] > 25: hist.popleft()
      # stop detected: standstill now, was >=10 mph within 25 s
      if v < 0.2 and hist and len(hist) > 2 and hist[-2][1] >= 0.2:
        fast = [h for h in hist if h[1] >= 4.5]
        if fast:
          t_fast = fast[-1][0]
          seg_h = [h for h in hist if h[0] >= t_fast]
          en_start = fast[-1][3]
          if en_start:
            who = "openpilot" if all(h[3] for h in seg_h) else "took_over"
            haslead = "lead" if seg_h[-1][5] or fast[-1][5] else "nolead"
            stops[(who, haslead, pers)] += 1
            if who == "openpilot": stopdecel[haslead].append(min(h[2] for h in seg_h))
          else:
            stops[("manual", "", "")] += 1
      # launches: from standstill to 15 mph
      if v < 0.2: launch = dict(t=t, en=en, amax=0, pers=pers)
      elif launch:
        launch["amax"] = max(launch["amax"], cs.aEgo)
        if not en and launch["en"]: launch = None
        elif v >= 6.7:
          if t - launch["t"] < 20: launches[("openpilot "+launch["pers"]) if launch["en"] else "manual"].append((launch["amax"], t-launch["t"]))
          launch = None
print("stops:", dict(stops))
for k, l in stopdecel.items():
  l.sort(); print("openpilot self-stop peak decel", k, "n=%d median %.2f" % (len(l), l[len(l)//2]))
for k, l in launches.items():
  a = sorted(x[0] for x in l); tt = sorted(x[1] for x in l)
  print("launch 0-15mph", k, "n=%d peak accel median %.2f m/s2 (p90 %.2f), time median %.1fs" % (len(l), a[len(a)//2], a[int(len(a)*.9)], tt[len(tt)//2]))
