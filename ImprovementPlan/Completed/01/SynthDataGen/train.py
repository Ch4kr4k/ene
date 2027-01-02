"""Offline reference only. Run from the bundle root. Requires NumPy."""
from generate import CLASSES,vector,save,Path,json,sys,SCHEMA
import numpy as np
from validate import validate
def load(name):
 rows=[json.loads(l) for l in open('data/'+name+'.jsonl')]
 return np.array([vector(x['features']) for x in rows],np.float32),np.array([CLASSES.index(x['label']) for x in rows]),rows
def forward(x,p):
 a,b,c,d,e,f=p
 h=np.maximum(0,x@a+b); g=np.maximum(0,h@c+d)
 z=g@e+f; y=np.exp(z-z.max(1,keepdims=True))
 return h,g,z,y/y.sum(1,keepdims=True)
def train():
 rng=np.random.default_rng(63056)
 x,y,_=load('train'); vx,vy,_=load('validation')
 p=[]
 for i,j in [(16,32),(32,16),(16,3)]:
  p.extend([(rng.normal(size=(i,j))*(2/i)**.5).astype('f'),np.zeros(j,'f')])
 m=[np.zeros_like(w) for w in p]; v=[w.copy() for w in m]
 best=np.inf; t=0
 for epoch in range(1,101):
  ix=rng.permutation(len(x))
  for start in range(0,len(x),32):
   batch=ix[start:start+32]; xx=x[batch]; h,g,_,dz=forward(xx,p)
   dz[np.arange(len(batch)),y[batch]]-=1
   dz/=len(batch); dg=(dz@p[4].T)*(g>0); dh=(dg@p[2].T)*(h>0)
   grads=[xx.T@dh,dh.sum(0),h.T@dg,dg.sum(0),g.T@dz,dz.sum(0)]
   t+=1
   for a,b,w,grad in zip(m,v,p,grads):
    a*=.9; a+=.1*grad; b*=.999; b+=.001*grad**2
    w-=.001*(a/(1-.9**t))/(np.sqrt(b/(1-.999**t))+1e-8)
  loss=float(-np.log(np.maximum(forward(vx,p)[3][np.arange(len(vy)),vy],1e-12)).mean())
  if loss<best:
   best=loss; keep=[w.copy() for w in p]; at=epoch
  if epoch-at>=10: break
 return keep,at,best
def evaluate(p,at,loss,out):
 x,y,rows=load('test')
 _,_,z,prob=forward(x,p)
 pred=prob.argmax(1)
 cm=np.zeros((3,3),int); np.add.at(cm,(y,pred),1)
 assert sum(w.size for w in p)==1123 and all(np.isfinite(w).all() for w in p)
 metrics=dict(scope='synthetic teacher imitation only',numpy=np.__version__,best_epoch=at,validation_loss=loss,
  classes=CLASSES,confusion_true_rows=cm.tolist(),agreement=float((pred==y).mean()),
  direct_baseline=float((y==0).mean()),macro_f1=float((2*cm.diagonal()/(cm.sum(0)+cm.sum(1))).mean()))
 save(out/'metrics.json',metrics); print(metrics)
 save(out/'weights.json',dict(version=SCHEMA['version'],classes=CLASSES,shadow_only=True,
    **{k:w.T.tolist() for k,w in zip(['w1','b1','w2','b2','w3','b3'],p)}))
 cases=[]
 for cls in range(3):
  for null in [False,True]:
   i=next(i for i,row in enumerate(rows) if y[i]==cls and (row['features']['remaining_quota'] is None)==null)
   cases.append(dict(features=rows[i]['features'],x=x[i].tolist(),logits=z[i].tolist(),
                     softmax=prob[i].tolist(),predicted=CLASSES[pred[i]],teacher=CLASSES[cls]))
 save(out/'golden.json',cases)
if __name__=='__main__':
 validate(Path('data'))
 out=Path(sys.argv[1] if len(sys.argv)>1 else 'candidate');out.mkdir()
 evaluate(*train(),out)
