"""Bursts of fast (0.8-3 Hz) steering oscillation per drive, from modeleval.highway's cache.
Usage: python -m modeleval.highway_bursts"""
import collections
import numpy as np
from .highway_report import R,runs
tot=collections.defaultdict(lambda:[0,0,0]); W=[]
for r in sorted(R):
  D=[np.load(p) for _,p in sorted(R[r])]; f={k:i for i,k in enumerate(D[0]['f'])}
  segn=np.concatenate([[s]*len(x['t']) for (s,_),x in zip(sorted(R[r]),D)])
  d=np.concatenate([x['d'] for x in D]).astype(float); t=np.concatenate([x['t'] for x in D]); g=lambda k:d[:,f[k]]
  v=g('v'); k=tot[r]; k[0]=np.sum(v>24.6)/1200; k[1]=np.sum((v>24.6)&(g('lat')>0))/1200; k[2]=np.sum((v>20)&(g('en')>0))/1200
  ok=(v>20)&(g('lat')>0)&(g('blink')==0)&(g('press')==0)
  for sl in runs(ok,t,200):
    for i in range(sl.start,sl.stop-199,200):
      w=slice(i,i+200); vv=v[w]**2
      def sp(x):
        x=x-np.polyval(np.polyfit(np.arange(200),x,2),np.arange(200)); X=np.fft.rfft(x*np.hanning(200)); fr=np.fft.rfftfreq(200,.05); return X,fr
      A,fr=sp(g('c')[w]*vv); Dd,_=sp(g('cd')[w]*vv); G,_=sp(g('ang')[w]); T,_=sp(g('tq_out')[w]); LA,_=sp(g('la_des')[w]); 
      m=(fr>=.8)&(fr<=3); pk=np.flatnonzero(m)[np.abs(A[m]).argmax()]; n=2/(.375*200**2)
      rms=np.sqrt((np.abs(A[m])**2).sum()*n); b=slice(pk-1,pk+2)
      gain=np.abs(A[b]).sum()/np.abs(Dd[b]).sum(); ph=np.degrees(np.angle((A[b]*np.conj(Dd[b])).sum()))
      conc=(np.abs(A[b])**2).sum()/(np.abs(A[m])**2).sum()
      W.append((r,segn[i],t[i]-t[0],v[w].mean()*2.237,rms,fr[pk],gain,ph,conc,np.sqrt((np.abs(T[m])**2).sum()*n),g('delay')[i],np.median(np.abs(g('cd')[w]*vv)),g('pers')[i],g('en')[i],g('a')[w].std(),g('ltfric')[i],g('ltf')[i],np.sqrt((np.abs(G[m])**2).sum()*n)))
print("minutes >55mph / steering / >45 long on"); 
for r,k in sorted(tot.items()): print(r,np.round(k,1))
thr=.03
print("\nbursts: 10s windows with 0.8-3Hz lat acc rms >",thr)
for r in sorted({w[0] for w in W}):
  x=[w for w in W if w[0]==r]; b=[w for w in x if w[4]>thr]
  if len(x)<12: continue
  q=np.array([w[2:] for w in b],float) if b else None
  print(f"{r} {len(x)/6:.0f}min burst {100*len(b)/len(x):.0f}%",end=' ')
  if b:
    q0=np.median(q,0); print(f"mph {q0[1]:.0f} rms {q0[2]:.3f} f {q0[3]:.2f}Hz (iqr {np.percentile(q[:,3],25):.2f}-{np.percentile(q[:,3],75):.2f}) act/want {q0[4]:.2f} phase {q0[5]:.0f} conc {q0[6]:.2f} torq {q0[7]:.3f} latacc {q0[9]:.2f} wheel {q0[15]:.2f}")
  else: print()
print("\nby speed (Chronos vs older): burst share")
for nme,sel in (("Nov",lambda r:int(r[:8],16)<=0x22d),("Dec1-7",lambda r:0x232<=int(r[:8],16)<=0x249),("Chronos",lambda r:int(r[:8],16)>=0x285)):
  for lo,hi in ((45,55),(55,62),(62,68),(68,74),(74,79),(79,90)):
    x=[w for w in W if sel(w[0]) and lo<=w[3]<hi]
    if len(x)>10: print(f"  {nme:8s} {lo}-{hi}mph {len(x)/6:5.0f}min burst {100*np.mean([w[4]>thr for w in x]):3.0f}%  med rms {np.median([w[4] for w in x]):.4f}")
print("\ntimeline of burst share per 10 segs")
for r in ("00000285--72a7b4ea88","00000286--bb48c53edc","0000028b--a326009c4f"):
  c=collections.defaultdict(list)
  for w in W:
    if w[0]==r: c[w[1]//10*10].append((w[4]>thr,w[3],w[10]))
  print(r,' '.join(f"{s}:{100*np.mean([a for a,_,_ in x]):.0f}%@{np.mean([b for _,b,_ in x]):.0f}" for s,x in sorted(c.items())))
