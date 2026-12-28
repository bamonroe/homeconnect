# Runs a longitudinal_planner.py on the comma with real capnp messages: synthetic (all three personalities) and a recorded
# rlog. Publishes nothing; car off. The offline test uses stubs, so run this BEFORE installing any planner patch:
#   PYTHONPATH=/data/openpilot <venv python> on_device_planner_smoke.py <planner.py> <rlog.zst>
import sys, importlib.util, time
import openpilot.cereal.messaging as m
from openpilot.cereal import log, custom
from opendbc.car.structs import car
from openpilot.common.params import Params
spec=importlib.util.spec_from_file_location("lp", sys.argv[1]); lp=importlib.util.module_from_spec(spec); spec.loader.exec_module(lp)
P=Params()
CP=m.log_from_bytes(P.get("CarParamsPersistent"), car.CarParams)
b=P.get("CarParamsSPPersistent"); CPSP=m.log_from_bytes(b, custom.CarParamsSP) if b else custom.CarParamsSP.new_message().as_reader()
class SM(dict):
  def __init__(s):
    s.frame=0; s.updated={}; s.valid={}; s.alive={}; s.recv_frame={}; s.logMonoTime={}
  def __missing__(s,k):
    s.put(k, m.new_message(k)); return s[k]
  def put(s,k,msg):
    s[k]=getattr(msg.as_reader(),k); s.updated[k]=s.valid[k]=s.alive[k]=True; s.recv_frame[k]=s.frame; s.logMonoTime[k]=1
  def all_checks(s,*a,**k): return True
class PM:
  def send(s,k,msg): msg.to_bytes()
T=[10*(i/32)**2 for i in range(33)]
for name in ("aggressive","standard","relaxed"):
  pl=lp.LongitudinalPlanner(CP,CPSP); v=20.0; a=0.0; mx=0; t0=time.monotonic()
  for i in range(1200):
    sm=SM(); sm.frame=i
    c=m.new_message("carState"); c.carState.vEgo=v; c.carState.aEgo=a; c.carState.vCruise=90.0; c.carState.vCruiseCluster=90.0; sm.put("carState",c)
    s=m.new_message("selfdriveState"); s.selfdriveState.enabled=True; s.selfdriveState.personality=name; sm.put("selfdriveState",s)
    k=m.new_message("controlsState"); k.controlsState.longControlState="pid"; sm.put("controlsState",k)
    d=m.new_message("modelV2"); x=d.modelV2
    x.position.x=[v*t for t in T]; x.position.y=[0.]*33; x.position.z=[0.]*33; x.position.t=T
    x.velocity.x=[v]*33; x.velocity.y=[0.]*33; x.velocity.z=[0.]*33; x.velocity.t=T
    x.acceleration.x=[0.]*33; x.acceleration.y=[0.]*33; x.acceleration.z=[0.]*33; x.acceleration.t=T
    x.orientationRate.x=[0.]*33; x.orientationRate.y=[0.]*33; x.orientationRate.z=[0.]*33; x.orientationRate.t=T
    L=x.init('leadsV3',3)
    for l in L: l.prob=0.0; l.t=[0.,2.,4.,6.,8.,10.]; l.x=[200.]*6; l.y=[0.]*6; l.v=[v]*6; l.a=[0.]*6; l.xStd=[1.]*6; l.yStd=[1.]*6; l.vStd=[1.]*6; l.aStd=[1.]*6
    x.action.desiredAcceleration=0.03; sm.put("modelV2",d)
    pl.update(sm); pl.publish(sm,PM()); a=float(pl.output_a_target); mx=max(mx,a); v+=a*0.05
  print("OK synthetic",name,"peak %.2f"%mx,"end %.1f mph (set 55.9)"%(v*2.237),"%.1f ms/step"%((time.monotonic()-t0)/1200*1000))

# a real recorded segment
import zstandard, glob
seg=sys.argv[2]; raw=zstandard.ZstdDecompressor().stream_reader(open(seg,"rb")).read(1<<30)
pl=lp.LongitudinalPlanner(CP,CPSP); sm=SM(); n=0; pers=set()
for ev in log.Event.read_multiple_bytes(raw):
  w=ev.which()
  if w in ("carState","selfdriveState","controlsState","radarState","vehicleParameters","liveParameters","carControl","selfdriveStateSP","carStateSP","liveMapDataSP","modelV2"):
    sm[w]=getattr(ev,w); sm.updated[w]=sm.valid[w]=sm.alive[w]=True; sm.logMonoTime[w]=ev.logMonoTime; sm.recv_frame[w]=sm.frame
    if w=="modelV2" and "carState" in sm and "selfdriveState" in sm and "radarState" in sm and "controlsState" in sm:
      sm.frame+=1; pl.update(sm); pl.publish(sm,PM()); n+=1; pers.add(str(sm["selfdriveState"].personality))
print("OK recorded drive,",n,"planner cycles, profiles",pers)
