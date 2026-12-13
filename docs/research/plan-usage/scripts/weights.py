import pandas as pd, numpy as np, json
c=pd.read_csv('scan/calls.csv',low_memory=False); c['ts']=pd.to_datetime(c.ts,utc=True,errors='coerce')
c['ctx']=c.inp+c.cw5+c.cw1h+c.cr
price={'opus':1,'sonnet':0.5,'haiku':0.025,'fable':2}
c['fam']=c.model.str.extract(r'(opus|sonnet|haiku|fable)',expand=False).fillna('opus'); c['p']=c.fam.map(price)
H={'H1 API price':dict(inp=1,cw5=1.25,cw1h=2,cr=0.05,out=5),'H2 she-llac':dict(inp=1,cw5=1,cw1h=1,cr=0,out=5)}
def meta(f):
    try: return json.load(open(f[:-6]+'.meta.json',encoding='utf-8')).get('agentType','?')
    except Exception: return 'nometa'
fm={f:meta(f) for f in c[c['sub']==1].file.unique()}
c['type']=np.where(c['sub']==1,c.file.map(fm),'MAIN')
m0=c[c['sub']==0].sort_values(['file','ts']).copy(); m0['gap']=m0.groupby('file').ts.diff().dt.total_seconds()
for name,W in H.items():
    for k,w in W.items(): c['w_'+k]=c[k]*w*c.p
    c['w']=sum(c['w_'+k] for k in W); T=c.w.sum()
    print(f'\n######## {name}: total {T/1e9:.2f}G Opus-input-token units')
    print(' category shares:', {k: f"{c['w_'+k].sum()/T:.1%}" for k in W})
    print(' main vs sub:', (c.groupby('sub').w.sum()/T).round(3).to_dict())
    print(' by family:', (c.groupby('fam').w.sum()/T).round(3).to_dict())
    g=(c.groupby(['type','fam']).w.sum()/T).sort_values(ascending=False).head(8).round(3); print(' top type/model:', g.to_dict())
    m=c[(c['sub']==0)&(c.fam=='opus')]
    b=pd.cut(m.ctx,[0,50e3,100e3,150e3,200e3,250e3,300e3,400e3,500e3,1.1e6])
    print(' opus main per-call units by ctx:', m.groupby(b,observed=True).w.mean().round(0).to_dict())
    mm=c.loc[m0.index]; cold=(m0.gap>3600)&((m0.cw5+m0.cw1h)>0.5*m0.ctx)
    print(' cold resumes (>1h idle):', int(cold.sum()), ' share of all:', round(mm.w[cold].sum()/T,3))
    m['wnr']=m.w-m.w_cr
    print(' opus main non-read per call mean', round(m.wnr.mean()), ' output share', round((m.w_out.sum())/m.w.sum(),3))
