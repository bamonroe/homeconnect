#!/usr/bin/env python3
"""Low-speed steering weave per drive, from homeconnect telemetry blobs.

While openpilot steers (lat active, no blinker, no override, |angle|<45, drive),
counts steering-direction reversals of >=1.5 deg per minute and driver
overrides per minute, split <18 mph vs 18-35 mph. Usage: lowspeed-weave.py [since-date]
Telemetry is ~3 Hz, so treat the numbers as relative, not absolute.
"""
import json,glob,os,sys,datetime,collections
import sqlite3
# Read-only view of the prod DB (data dir from docker-compose.yml).
DB='/storage/homeconnect/homeconnect.db'
con=sqlite3.connect(f'file:{DB}?mode=ro',uri=True)
since=sys.argv[1] if len(sys.argv)>1 else '2026-11-10'
routes={fn:ms for fn,ms in con.execute(
    "select fullname,start_time_utc_millis from routes where start_time_utc_millis > strftime('%s',?)*1000",(since,))}
files=collections.defaultdict(list)
for p in glob.glob('/storage/homeconnect/blobs/*/*/*telemetry.json'):
    b=os.path.basename(p)[:-len('--telemetry.json')]
    dongle,rest=b.split('_',1); ts,rid,seg=rest.split('--')
    files[f"{ts}--{rid}"].append((int(seg),p))
def band_stats(samples,lo,hi):
    secs=0;rev=0;amp=[];ovr=0;prev_ovr=False
    run=[]
    def flush(run):
        nonlocal rev
        # count direction reversals with >=1.5 deg swing
        if len(run)<3: return
        d=0;ext=run[0]
        for s in run[1:]:
            if d>=0 and s<ext-1.5: 
                if d>0: rev+=1; amp.append(abs(ext-s))
                d=-1;ext=s
            elif d<=0 and s>ext+1.5:
                if d<0: rev+=1; amp.append(abs(ext-s))
                d=1;ext=s
            elif (d>0 and s>ext) or (d<0 and s<ext): ext=s
    last_t=None
    for s in samples:
        ok = s['lat'] and lo<=s['speed']<hi and not s['lb'] and not s['rb'] and abs(s['steer'])<45 and s['gear']=='drive'
        if ok and s['steer_override'] and not prev_ovr: ovr+=1
        prev_ovr = s['steer_override'] if ok else False
        if ok and not s['steer_override']:
            if last_t is not None and s['t']-last_t<1: secs+=s['t']-last_t
            run.append(s['steer']); last_t=s['t']
        else:
            flush(run); run=[]; last_t=None
    flush(run)
    return secs,rev,ovr,amp
out=[]
for rk,segs in files.items():
    full=None
    for fn,ms in routes.items():
        if fn.endswith(rk): full=ms
    if full is None: continue
    S=[]
    for seg,p in sorted(segs):
        try: S+=json.load(open(p))
        except Exception: pass
    S.sort(key=lambda s:s['t'])
    r=[rk,datetime.datetime.fromtimestamp(full/1000)]
    for lo,hi in [(2,18),(18,35)]:
        r.append(band_stats(S,lo,hi))
    out.append(r)
out.sort(key=lambda r:r[1])
for rk,dt,(s1,r1,o1,a1),(s2,r2,o2,a2) in out:
    if s1<60: continue
    f=lambda s,r,o: f"{s/60:5.1f}min rev/min {r/(s/60):5.1f} ovr/min {o/(s/60) if s else 0:4.2f}" if s>30 else " "*36
    print(dt.strftime('%m-%d %H:%M'),rk[:20], "| <18mph:",f(s1,r1,o1)," | 18-35:",f(s2,r2,o2))
