"""Recreate and verify the v1 release. Run without -O."""
from generate import *
from tempfile import TemporaryDirectory
def validate(root):
 if not __debug__: raise RuntimeError('Assertions required')
 with TemporaryDirectory() as tmp:
  generate(Path(tmp))
  for p in Path(tmp).iterdir():
   assert p.read_bytes()==(root/p.name).read_bytes(),p.name
 vectors=set(); groups=set()
 for split,size in [('train',8400),('validation',1800),('test',1800)]:
  rows=[json.loads(x) for x in (root/(split+'.jsonl')).read_text().splitlines()]
  assert len(rows)==size and set(r['label'] for r in rows)==set(CLASSES)
  for i in range(0,size,4):
   task=rows[i]['task_id']; assert task not in groups
   groups.add(task); prev=None
   for j,row in enumerate(rows[i:i+4]):
    assert row['task_id']==task and row['step']==j
    f=row['features']; assert list(f)==NAMES
    for name,cap,_ in FIELDS:
     v=f[name]
     if v is None: assert name=='remaining_quota'
     else:
      assert math.isfinite(v) and v>=0
      if cap==1: assert v<=1
      else: assert type(v)==int
    assert f['compilation_failures']<=f['verification_failures']<=min(16,f['tool_calls'])
    assert f['repeated_calls']<=min(16,f['tool_calls']) and f['active_workers']<=3
    if prev:
     for k in ['tool_calls','tokens_consumed','files_touched','execution_seconds','compactions']:
      assert prev[k]<=f[k]
     if f['remaining_quota'] is not None: assert f['remaining_quota']<=prev['remaining_quota']
    prev=f
    assert teacher(f)==(row['teacher_scores'],row['label'])
    vec=tuple(vector(f)); assert vec not in vectors
    vectors.add(vec)
 print('Verified',len(groups),'tasks and',len(vectors),'unique normalized vectors')
if __name__=='__main__': validate(Path(sys.argv[1] if len(sys.argv)>1 else 'data'))
