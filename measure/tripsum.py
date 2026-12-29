# python3 tripsum.py NAME=dir ... : dirs hold RUN.log (requests as the service saw them) and RUN.out (marks)
import sys,json,glob,re,statistics as st,collections
def chain(rs):
    best=[]; m=0
    for r in sorted(rs,key=lambda r:r['s']):
        d=1+max([c for e,c in best if e<=r['s']],default=0); best.append((r['e'],d)); m=max(m,d)
    return m
def idle(r): return r['cmd']=='/use/get/memory/cell' or (r['cmd']=='' and r['up']=='621')
def one(f):
    rs=[json.loads(l) for l in open(f) if l.startswith('{')]; out=collections.OrderedDict()
    ms=[json.loads(l.split('ZZMARK ')[1]) for l in open(f[:-4]+'.out',errors='replace') if 'ZZMARK' in l]
    space=collections.Counter(r['sub'] for r in rs if r['who']=='zz1' and 'put/archive' in r['cmd']).most_common()
    subs={w:{r['sub'] for r in rs if r['who']==w and r['sub']} for w in ('zz1','zz3')}; shared=subs['zz1']&subs['zz3']; sp=sorted(shared,key=lambda x:-sum(r['sub']==x for r in rs))[0]
    for m in ms:
        w=[r for r in rs if r['who']==m['who'] and m['begin']<=r['s']<=m['quiet'] and not r['socket']]
        reads=[r for r in w if 'get/archive' in r['cmd']]; early=[r for r in reads if r['e']<=m['shown']]
        q=collections.OrderedDict(shown=m['shown']-m['begin'])
        n=re.sub(r' \d$','',m['step']); first=m['step'].endswith(' 0')
        if n.startswith('4'):
            p=[r for r in w if r['cmd']=='/use/put/memory/cell' and r['sub']==sp]
            if p:
                e=p[0]['e']; x=[r for r in w if r['sub']==sp and r['e']<=e]; q['at server']=e-m['begin']; q['requests to the server']=len(x); q['in a row']=chain(x); q['KB up']=sum(int(r['up'] or 0) for r in x)/1024
            else: q['at server']=None
            q['all writes']=sum('put' in r['cmd'] for r in w)
        elif n.startswith('5'):
            o=[r for r in rs if r['who']!=m['who'] and r['cmd']=='/use/put/memory/cell' and r['sub']==sp and r['s']>=m['begin']]
            e=o[0]['e']; q['shown after it is at the server']=m['shown']-e
            a=[r for r in w if r['sub']==sp and r['s']>=e-60 and r['e']<=m['shown']]; # the ask that found it, and what followed
            k=[r for r in a if 'archive' in r['cmd']]; a0=max([r['s'] for r in a if r['cmd']=='/use/get/memory/cell' and (not k or r['e']<=k[0]['s'])],default=None)
            a=[r for r in a if a0 is not None and r['s']>=a0]; q['waited for the next ask']=None if a0 is None else a0-e; q['requests']=len(a); q['in a row']=chain(a); q['KB']=sum(r['down'] or 0 for r in a)/1024; q['from ask to shown']=None if a0 is None else m['shown']-a0
        else:
            q['requests till shown']=sum(r['e']<=m['shown'] for r in w); q['block reads till shown']=len(early); q['KB till shown']=sum(r['down'] or 0 for r in early)/1024; q['block reads in a row till shown']=chain(early)
            q['block reads']=len(reads); q['KB read']=sum(r['down'] or 0 for r in reads)/1024; q['block reads in a row']=chain(reads); q['last block at']=max(r['e'] for r in reads)-m['begin'] if reads else None
            q['other requests that are no asking']=sum(not idle(r) for r in w)-len(reads)
        out.setdefault(n+(' (first)' if first else ''),[]).append(q)
    return out
if __name__=='__main__':
    data=collections.OrderedDict()
    for a in sys.argv[1:]:
        n,d=a.split('='); acc=collections.OrderedDict()
        for f in sorted(glob.glob(d+'/*.log')):
            if 'ZZDONE' not in open(f[:-4]+'.out',errors='replace').read(): print('incomplete',f); continue
            for k,v in one(f).items(): acc.setdefault(k,[]).extend(v)
        data[n]=acc
    def f(v):
        v=[x for x in v if x is not None]
        return '-' if not v else '%g'%round(v[0],1) if len(set(v))==1 else '%.0f (%.0f to %.0f)'%(st.median(v),min(v),max(v))
    keys=[]
    for a in data.values(): keys+=[k for k in a if k not in keys]
    for k in keys:
        print('\n## '+k); qs=[]
        for a in data.values():
            for v in a.get(k,[]): qs+=[q for q in v if q not in qs]
        print('| | '+' | '.join('%s, n=%d'%(n,len(a.get(k,[]))) for n,a in data.items())+' |\n|---'*1+'|---'*len(data)+'|')
        for q in qs: print('| '+q+' | '+' | '.join(f([x.get(q) for x in a.get(k,[])]) for a in data.values())+' |')
