import pandas as pd, json, sys, pathlib
projects=(pathlib.Path.home()/'.claude'/'projects').as_posix()+'/'
files=[l.strip().replace('./',projects) for l in open(sys.argv[1])]
c = pd.read_csv('scan/calls.csv', low_memory=False); c['ts']=pd.to_datetime(c.ts,utc=True,errors='coerce')
c['ctx']=c.inp+c.cw5+c.cw1h+c.cr; c['w']=c.inp+1.25*c.cw5+2*c.cw1h+0.1*c.cr+5*c.out
c['file']=c.file.str.replace('\\','/')
t = pd.read_csv('scan/tools.csv', low_memory=False); t['ts']=pd.to_datetime(t.ts,utc=True,errors='coerce'); t['file']=t.file.str.replace('\\','/')
rows=[]
for f in files:
    hts=None; L=0
    for line in open(f,encoding='utf-8',errors='replace'):
        if '"type":"user"' in line and '## Standing instructions from the user' in line:
            d=json.loads(line); hts=pd.to_datetime(d['timestamp'],utc=True); L=len(line); break
    if hts is None: continue
    x=c[(c.file==f)].sort_values('ts'); before=x[x.ts<hts]; after=x[x.ts>=hts]
    if len(after)<21: continue
    if len(before) and after.ctx.iloc[0] > 0.6*before.ctx.iloc[-1]: continue  # not a fresh context
    tt=t[(t.file==f)&(t.ts>=hts)&(t.ts<=after.ts.iloc[20])]
    rows.append(dict(prev=before.ctx.iloc[-1] if len(before) else None, ho_chars=L, ctx0=after.ctx.iloc[0], cr0=after.cr.iloc[0],
      cw_first=(after.cw1h+after.cw5).iloc[0], ctx20=after.ctx.iloc[20], cw20=(after.cw1h+after.cw5).iloc[:21].sum(),
      read20=tt[tt.tool=='Read'].chars.sum()/4, shell20=tt[tt.tool.isin(['Bash','PowerShell','Grep','Glob'])].chars.sum()/4, n=len(after)))
r=pd.DataFrame(rows); print('fresh handover sessions with >=21 calls:', len(r))
print(r.describe(percentiles=[.25,.5,.75]).round(0).to_string())
