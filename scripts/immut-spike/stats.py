import json,sys,collections
def load(path): return [json.loads(l) for l in open(path) if l.strip()]
def summarize(name, progs, user=True):
    n=cen=pre=con=ref=0; dyn=rdyn=0; sc=scimm=small=0
    why=collections.Counter(); mapw=mapn=0; pw=pc=pp=pr=0
    rs={k:collections.Counter() for k in ('taint','taint_refined','taint_conservative')}
    for p in progs:
        ls=[l for l in p['layouts'] if l['kind']!='map' and (l['user']==user)]
        n+=len(ls); c=sum(1 for l in ls if l['static_write'] is None); r=sum(1 for l in ls if l['taint'] is None); k=sum(1 for l in ls if l['taint_conservative'] is None); f=sum(1 for l in ls if l.get('taint_refined') is None)
        cen+=c; pre+=r; con+=k; ref+=f
        pw+= c<len(ls); pp+= r<len(ls); pc+= k<len(ls); pr+= f<len(ls)
        for l in ls:
            for kk in rs:
                if l.get(kk): rs[kk][l[kk]['reason'] + (' (alias)' if 'aliases' in l[kk]['via'] else '')]+=1
            if l['in_dyn']: dyn+=1; why[l['dyn_why'] if l['dyn_why'].startswith(('runtime-call','intrinsic')) else l['dyn_why'].split(':')[0]]+=1
            if l.get('refined_in_dyn'): rdyn+=1
            if l['all_scalar']:
                sc+=1
                if l.get('taint_refined') is None: scimm+=1
                if l.get('taint_refined') is None and l['nfields']<=4: small+=1
        ms=[l for l in p['layouts'] if l['kind']=='map' and l['user']==user]
        mapn+=len(ms); mapw+=sum(1 for l in ms if l['static_write'])
    pct=lambda a: f"{a} ({100*a/n:.1f}%)" if n else str(a)
    print(f"## {name}: programs={len(progs)} packed layouts={n}")
    print(f"   immutable: census={pct(cen)} conservative={pct(con)} precise(1 Dyn)={pct(pre)} refined(value-flow)={pct(ref)}")
    print(f"   programs with a tainted layout: census={pw} conservative={pc} precise={pp} refined={pr}; programs with a dynamic write={sum(1 for p in progs if p['dyn_written'])}")
    print(f"   exposure: held by global Dyn precise={pct(dyn)} refined={pct(rdyn)}; all-scalar={sc}, immutable={scimm}, <=4 fields={small}; map-backed types={mapn}, written={mapw}")
    for kk in rs: print("   reasons",kk,dict(rs[kk]))
    print("   dyn_why:", why.most_common(8))
for name,path in [a.split('=') for a in sys.argv[1:]]:
    progs=load(path)
    summarize(name+" [user]", progs, True)
    summarize(name+" [stdlib-only]", progs, False)
