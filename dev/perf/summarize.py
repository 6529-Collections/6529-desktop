import json,glob,sys,statistics as st,os
def med(v): v=[x for x in v if x is not None]; return (st.median(v),min(v),max(v),len(v)) if v else None
def fmt(m,div=1,u=''): return '-' if not m else f"{m[0]/div:.2f}{u} ({m[1]/div:.2f}-{m[2]/div:.2f}, n={m[3]})" if div!=1 else f"{m[0]:.0f}{u} ({m[1]:.0f}-{m[2]:.0f}, n={m[3]})"
for pat in sys.argv[1:]:
    runs=[json.load(open(f)) for f in sorted(glob.glob(pat)) if not f.endswith('tsv')]
    if not runs: continue
    priv=lambda s: sum(p['wsPrivate'] for p in s['procs'])/1048576 if s else None
    ws=lambda s: sum(p['ws'] for p in s['procs'])/1048576 if s else None
    print(f"== {pat} ({len(runs)} runs)")
    print("  cpu before %:", fmt(med([r['systemCpuBefore'] for r in runs])))
    print("  first window ms:", fmt(med([r.get('firstWindowMs') for r in runs])))
    print("  web FCP ms:", fmt(med([r.get('webFcpMs') for r in runs])))
    print("  usable ms:", fmt(med([r.get('usableMs') for r in runs])))
    if runs[0].get('sampleHome'):
        print("  home privWS MiB:", fmt(med([priv(r['sampleHome']) for r in runs])))
        print("  home WS(sum) MiB:", fmt(med([ws(r['sampleHome']) for r in runs])))
        print("  wave privWS MiB:", fmt(med([priv(r.get('sampleWave')) for r in runs])))
        print("  idle CPU % core:", med([r['idleCpuPctOfCore'] for r in runs]))
        print("  procs:", med([len(r['sampleHome']['procs']) for r in runs]), "handles:", med([sum(p['handles'] for p in r['sampleHome']['procs']) for r in runs]))
        # per-name breakdown medians
        names={}
        for r in runs:
            agg={}
            for p in r['sampleHome']['procs']: agg[p['name']]=agg.get(p['name'],0)+p['wsPrivate']/1048576
            for k,v in agg.items(): names.setdefault(k,[]).append(v)
        print("  home privWS by name:", {k:round(st.median(v),1) for k,v in names.items()})
        names={}
        for r in runs:
            agg={}
            for p in (r.get('sampleWave') or {'procs':[]})['procs']: agg[p['name']]=agg.get(p['name'],0)+p['wsPrivate']/1048576
            for k,v in agg.items(): names.setdefault(k,[]).append(v)
        print("  wave privWS by name:", {k:round(st.median(v),1) for k,v in names.items()})
