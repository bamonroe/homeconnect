"""Highway steering sway + why cruise sits below its set speed, from modeleval.highway's cache.
Usage: python -m modeleval.highway_report"""
import collections, glob, os
import numpy as np
B = [(.05, .15), (.15, .4), (.4, 1.), (1., 3.)]
R = collections.defaultdict(list)
for p in glob.glob("/eval/.work/hw/*.npz"):
  r, s = os.path.basename(p)[:-4].rsplit("--", 1); R[r].append((int(s), p))

def runs(ok, t, n):
  i = 0
  while i < len(ok):
    if not ok[i]: i += 1; continue
    j = i + 1
    while j < len(ok) and ok[j] and t[j] - t[j-1] < .12: j += 1
    if j - i >= n: yield slice(i, j)
    i = j

def bands(x):
  x = x - np.polyval(np.polyfit(np.arange(len(x)), x, 2), np.arange(len(x)))
  X = np.abs(np.fft.rfft(x * np.hanning(len(x))))**2 * 2 / (.375 * len(x)**2); f = np.fft.rfftfreq(len(x), .05)
  return [X[(f >= a) & (f < b)].sum() for a, b in B], X, f

def main():
  print("STEERING >55 mph, openpilot steering, no blinker/hands. RMS by band (Hz)", B)
  for r in sorted(R):
    D = [np.load(p) for _, p in sorted(R[r])]
    f = {k: i for i, k in enumerate(D[0]["f"])}
    d = np.concatenate([x["d"] for x in D]).astype(float); t = np.concatenate([x["t"] for x in D])
    g = lambda k: d[:, f[k]]
    v = g("v"); ok = (v > 24.6) & (g("lat") > 0) & (g("blink") == 0) & (g("press") == 0)
    acc = collections.defaultdict(list); lags = []; peak = []
    for sl in runs(ok, t, 400):
      for i in range(sl.start, sl.stop - 399, 400):
        w = slice(i, i + 400); vv = v[w]**2
        for k, x in (("actual lat acc", g("c")[w] * vv), ("wanted lat acc", g("cd")[w] * vv), ("wheel deg", g("ang")[w])):
          acc[k].append(bands(x)[0])
        if min(g("pl")[w].min(), g("pr")[w].min()) > .5:
          b, X, fr = bands((g("lane_l")[w] + g("lane_r")[w]) / 2); acc["lane pos m"].append(b)
          m = (fr >= .05) & (fr < 1); peak.append(fr[m][X[m].argmax()])
        x, y = g("cd")[w] * vv, g("c")[w] * vv; x = x - x.mean(); y = y - y.mean()
        cc = [np.dot(x[:400-k], y[k:]) for k in range(0, 30)]; lags.append(np.argmax(cc) * .05)
    n = len(lags)
    if n < 10: continue
    print(f"\n{r} n={n*20/60:.0f}min lag={np.median(lags):.2f}s sway-peak={np.median(peak) if peak else 0:.2f}Hz delay={np.median(g('delay')[ok]):.2f} factor={np.median(g('ltf')[ok]):.2f} fric={np.median(g('ltfric')[ok]):.3f} hands/min={np.sum(np.diff(g('press')[v>24.6])>0)/(np.sum(v>24.6)/1200):.1f}")
    for k, x in acc.items(): print(f"   {k:15s}", *[f"{np.sqrt(np.mean(np.array(x)[:, i])):.4f}" for i in range(4)])

  print("\nCRUISE >45 mph, openpilot speed control, no pedals")
  SRC = ["cruise", "lead", "lead", "lead", "e2e(model)"]
  for r in sorted(R):
    D = [np.load(p) for _, p in sorted(R[r])]
    d = np.concatenate([x["d"] for x in D]).astype(float); f = {k: i for i, k in enumerate(D[0]["f"])}
    g = lambda k: d[:, f[k]]
    v = g("v"); gap = (g("cruise") - v) * 2.237; en = (g("en") > 0) & (g("brake") == 0) & (g("cruise") < 60) & (v > 20)
    gas = np.mean(g("gas")[en]) if en.sum() else 0; en &= g("gas") == 0
    if en.sum() < 6000: continue
    clear = (g("lead") == 0) | (g("dRel") > 3 * v)
    for name, m0 in (("relaxed", g("pers") == 2), ("standard", g("pers") == 1), ("aggr", g("pers") == 0)):
      m = en & m0
      if m.sum() < 3000: continue
      low = m & (gap > 3); lc = low & clear
      s = [f"{n}:{100*np.mean(np.isin(g('src')[low], ix)):.0f}%" for n, ix in (("cruise", [0]), ("lead", [1, 2, 3]), ("model", [4]))] if low.sum() else []
      print(f"{r} {name:8s} {m.sum()/1200:.0f}min gas={100*gas:.0f}% set={np.median(g('cruise')[m])*2.237:.0f} gap_med={np.median(gap[m]):.1f} below3={100*low.sum()/m.sum():.0f}% limiter {s} | clear road: gap_med={np.median(gap[m&clear]) if (m&clear).any() else 0:.1f} below3={100*lc.sum()/max(1,(m&clear).sum()):.0f}% "
            f"accel then={np.mean(g('a')[lc]) if lc.any() else 0:.2f} model={np.mean(g('mA')[lc]) if lc.any() else 0:.2f} modelplan-v mph={np.mean((g('p10')-v)[lc])*2.237 if lc.any() else 0:.1f} scc={100*np.mean(g('scc')[lc]) if lc.any() else 0:.0f}%")

if __name__ == "__main__":
  main()
