"""Independent scalar inference check with standard library only."""
from generate import Path,json,math,CLASSES,SCHEMA,sys
def run(root):
 if not __debug__: raise RuntimeError('Assertions required')
 model=json.loads((root/'weights.json').read_text())
 assert model['version']==SCHEMA['version'] and model['classes']==CLASSES and model['shadow_only'] is True
 cases=json.loads((root/'golden.json').read_text())
 assert len(cases)==6
 def check(a,b,tol):
  assert len(a)==len(b) and all(abs(i-j)<=tol for i,j in zip(a,b))
 for row in cases:
  raw=row['features']
  x=[-1 if raw[k['name']] is None else min(1,raw[k['name']]/k['cap']) for k in SCHEMA['fields']]
  check(x,row['x'],1e-6)
  for n,size in enumerate([32,16,3],start=1):
   w,b=model['w'+str(n)],model['b'+str(n)]
   assert len(w)==len(b)==size and all(len(r)==len(x) for r in w)
   x=[sum(u*v for u,v in zip(r,x))+a for r,a in zip(w,b)]
   if n<3: x=[max(v,0) for v in x]
  check(x,row['logits'],1e-4)
  ex=[math.exp(v-max(x)) for v in x]
  check([v/sum(ex) for v in ex],row['softmax'],1e-5)
  assert CLASSES[x.index(max(x))]==row['predicted']
 print('Passed all six golden vectors')
if __name__=='__main__': run(Path(sys.argv[1] if len(sys.argv)>1 else 'reference'))
