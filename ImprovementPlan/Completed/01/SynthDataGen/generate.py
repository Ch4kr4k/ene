"""Ene v1 synthetic decision fixtures. Python 3.12, no dependencies or session input."""
import json, random, math, hashlib, sys
from collections import Counter
from pathlib import Path
SEED=63056
CLASSES=['direct','coordinated','orchestrated']
# name, maximum before clipping, signal definition
FIELDS=[
 ('context_utilization',1,'Occupied input tokens / active usable input window after output reserve'),
 ('files_touched',64,'Distinct workspace paths successfully edited so far'),
 ('independent_subtasks',8,'Ready delegable units with distinct ownership and no unmet dependencies'),
 ('tool_calls',128,'Cumulative completed tool calls including failures'),
 ('repeated_calls',16,'Repeated equivalent calls without progress among last 16 completions'),
 ('compilation_failures',8,'Failed build attempts among last 16 tool completions'),
 ('error_recurrence',1,'Repeated error signatures / error events in last 16 completions, zero if none'),
 ('tokens_consumed',131072,'Cumulative input plus output tokens across task including workers'),
 ('remaining_quota',1,'Known remaining fraction of binding provider allowance, null when unavailable'),
 ('active_workers',3,'Running children at observation time, excluding primary'),
 ('dependency_depth',10,'Longest chain of remaining dependent work units, in edges'),
 ('execution_seconds',3600,'Elapsed active task seconds excluding pauses'),
 ('progress_rate',1,'Fraction of last 8 completions with new evidence, accepted edits or passed checks, zero if empty'),
 ('compactions',4,'Cumulative context compactions'),
 ('verification_failures',8,'Failed verification runs in last 16 completions, including failed builds'),
 ('estimated_complexity',1,'0.45*min(planned_units/10,1)+0.35*min(modules/6,1)+0.20*min(required_checks/5,1)')]
NAMES=[f[0] for f in FIELDS]
SCHEMA={'version':'ene.strategy.v1','classes':CLASSES,'input':'use features only, in index order',
 'normalization':'float32(min(raw/cap,1)), null quota maps to -1, raw counts may exceed cap',
 'fields':[dict(index=i,name=n,cap=c,description=d) for i,(n,c,d) in enumerate(FIELDS)]}
# units, modules, required checks, typical ready width, dependency depth, difficulty
PROFILES={
 'explain_api':(1,1,0,0,0,.05),'single_edit':(2,1,1,1,1,.10),
 'docs_batch':(7,4,1,4,1,.15),'test_expansion':(8,4,4,5,2,.25),
 'cross_crate':(12,7,5,5,4,.55),'serial_migration':(12,5,5,1,9,.60),
 'build_repair':(5,3,3,1,3,.75),'context_pressure':(7,5,3,2,4,.35),
 'review':(6,4,4,3,2,.32),'limited_quota':(10,6,4,5,3,.40),
 'worker_recovery':(9,6,4,4,3,.70),'integration':(11,6,5,6,3,.60)}
def vector(f):
 return [-1. if f[n] is None else min(f[n]/c,1.) for n,c,_ in FIELDS]
def teacher(f):
 # Preference scores are invented priors. No measured utility or billing.
 ctx,files,width,calls,rep,build,err,tokens,q,workers,depth,secs,progress,comp,fail,cx=vector(f)
 q=.45 if q<0 else q
 pressure=.45*rep+.18*err+.17*fail+.10*build+.10*ctx
 load=.6*cx+.15*files+.10*calls+.05*secs+.05*tokens+.05*comp
 cost=max(0,.4-q)
 direct=.70+.20*progress-.35*load-.32*pressure
 coord=.18+.46*load+.46*pressure+.12*min(1,width*8)-.47*cost-.08*depth+.06*workers
 orch=-.08+.66*load+.92*width+.16*pressure-.38*depth-1.08*cost+.08*workers
 if f['independent_subtasks']==0: coord=-1.
 if f['independent_subtasks']<2: orch=-1.
 scores=[round(v,6) for v in (direct,coord,orch)]
 return scores,CLASSES[max(range(3),key=scores.__getitem__)]
def trajectory(r,profile,task):
 u,m,k,w,d,diff=PROFILES[profile]
 u=max(1,u+r.randint(-1,2)); m=max(1,m+r.randint(-1,1))
 total=max(2,u*r.randint(2,6))
 quota=None if r.random()<.18 else r.uniform(.01,.19) if profile=='limited_quota' else r.uniform(.22,1)
 tokens=r.randint(300,4800); seconds=0; files=0; comps=0
 ctx=r.uniform(.68,.96) if profile=='context_pressure' else r.uniform(.04,.5)
 width=min(u,max(0,w+r.choice([-1,0,0,1]))) if w else 0
 depth=min(u-1,max(0,d+r.randint(-1,1)))
 events=[]; progress_count=0
 for step in range(4):
  if step:
   for _ in range(max(1,int(total*r.uniform(.18,.42)))):
    failed=r.random()<diff*.58
    repeat=r.random()<diff*.45
    verify=failed and r.random()<.7
    build=verify and r.random()<.65
    progress=not repeat and (not failed or r.random()<.15) and r.random()<.86
    signature=r.randint(0,2) if failed else None
    events.append((repeat,build,signature,verify,progress))
    progress_count+=int(progress)
    if progress and profile not in ('explain_api','review') and r.random()<.4:
     files+=r.randint(1,3)
    delta=r.randint(350,3700); tokens+=delta; seconds+=r.randint(1,53)
    ctx+=r.uniform(.005,.06)
    if ctx>.96: ctx=r.uniform(.27,.52); comps+=1
    if quota is not None: quota=max(0,quota-delta/360000)
  remaining=max(1,u-progress_count//3)
  ready=min(remaining,max(0,width+(r.choice([-1,0,1]) if step and width else 0)))
  active=0 if not step else r.randint(0,min(3,max(0,remaining-ready),width))
  window=events[-16:]; errors=[a[2] for a in window if a[2] is not None]
  values=[round(ctx,5),files,ready,len(events),sum(a[0] for a in window),
   sum(a[1] for a in window),round((len(errors)-len(set(errors)))/max(1,len(errors)),5),
   tokens,None if quota is None else round(quota,5),active,min(depth,remaining-max(1,ready+active)),seconds,
   round(sum(a[4] for a in events[-8:])/max(1,len(events[-8:])),5),comps,
   sum(a[3] for a in window),round(.45*min(u/10,1)+.35*min(m/6,1)+.2*min(k/5,1),5)]
  f=dict(zip(NAMES,values,strict=True)); scores,y=teacher(f)
  yield dict(task_id=task,scenario=profile,step=step,features=f,teacher_scores=scores,label=y)
def save(p,data):
 p.write_text(json.dumps(data,indent=2,allow_nan=False)+'\n')
def generate(out):
 out.mkdir(parents=True,exist_ok=True)
 if any(out.iterdir()): raise SystemExit('Choose an empty output directory')
 save(out/'schema.json',SCHEMA)
 r=random.Random(SEED); summary={'seed':SEED,'source':'synthetic heuristics only','splits':{}}
 for split,n in [('train',175),('validation',38),('test',37)]:
  rows=[]
  for i,name in enumerate(PROFILES):
   for j in range(n+(0 if i<6 or split=='train' else (1 if split=='test' else -1))):
    rows.extend(trajectory(r,name,f'{split}-{name}-{j:03}'))
  p=out/(split+'.jsonl')
  p.write_text(''.join(json.dumps(row,separators=(',',':'),allow_nan=False)+'\n' for row in rows))
  summary['splits'][split]=dict(tasks=len(rows)//4,rows=len(rows),
     labels=dict(Counter(a['label'] for a in rows)),sha256=hashlib.sha256(p.read_bytes()).hexdigest())
 save(out/'manifest.json',summary)
if __name__=='__main__': generate(Path(sys.argv[1] if len(sys.argv)>1 else 'generated'))
