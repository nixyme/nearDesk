"""Reconcile local-clock timings by capture epoch; no cross-host latency claim."""
import argparse, collections, datetime, gzip, json, math, re
from pathlib import Path

def read(path):
    if not path.exists(): path = Path(str(path) + '.gz')
    with (gzip.open(path, 'rt') if str(path).endswith('.gz') else open(path)) as f:
        return [json.loads(line) for line in f if line.strip()]

def keyed(rows, client=False):
    last, epochs, arrivals = {}, collections.defaultdict(int), {}
    for r in rows:
        stream = (r['stage'], r['display'])
        if client and r['stage'] != 'T3':
            # A whole keyframe epoch can have no decoded picture. Its PTS reset
            # must still count: resolve decode/submit using the arrival history.
            r['key'] = arrivals[(r['display'], r['pts'])]
            continue
        if r['pts'] <= last.get(stream, -1):
            epochs[stream] += 1
        last[stream] = r['pts']
        r['key'] = (epochs[stream], r['display'], r['pts'])
        if client:
            arrivals[(r['display'], r['pts'])] = r['key']
    return rows

def old_submissions(rows):
    # One worker per display: each T4 group precedes one callback, followed by
    # its old per-PTS T5 group. T3 from the receiving thread can interleave.
    result, pending = [], {}
    for r in rows:
        d = r['display']
        if r['stage'] == 'T4':
            if d in pending:
                result.append(pending.pop(d))
        elif r['stage'] == 'T5':
            pending[d] = r
    return result + list(pending.values())

def stats(values):
    s = sorted(values)
    if not s: return {'n': 0}
    return {'n': len(s), **{k:s[min(len(s)-1,math.ceil(len(s)*p)-1)] for k,p in [('p50',.5),('p95',.95),('p99',.99)]}, 'max':s[-1]}

def analyze(root, phase, old=False):
    h=keyed(read(root/f'host-{phase}.jsonl'))
    c=keyed(read(root/f'client-{phase}.jsonl'),client=True)
    motion=json.loads((root/f'{phase}-motion.json').read_text(encoding='utf-8-sig'))
    start,end=[datetime.datetime.fromisoformat(re.sub(r'(\.\d{6})\d+',r'\1',motion[x])).timestamp()*1000 for x in ['start','end']]
    start+=5000;end-=5000
    streams={s:{r['key']:r for r in h+c if r['stage']==s} for s in ['T1','T2','T3','T4','T5']}
    if old: streams['T5']={r['key']:r for r in old_submissions(c)}
    cohort={k for k,r in streams['T2'].items() if start<=r['wall_ms']<=end}
    stages={}
    for s in streams:
        selected=sorted([r for k,r in streams[s].items() if k in cohort],key=lambda r:r['mono_ms'])
        gaps=[b['mono_ms']-a['mono_ms'] for a,b in zip(selected,selected[1:])]
        span=(selected[-1]['mono_ms']-selected[0]['mono_ms'])/1000 if len(selected)>1 else 0
        stages[s]={'count':len(selected),'span_s':span,'fps_between_first_last':(len(selected)-1)/span if span else None,'count_per_host_window_s':len(selected)/((end-start)/1000),'gap_ms':stats(gaps)}
        if s=='T5': stages[s]['largest_gaps']=[{'gap_ms':b['mono_ms']-a['mono_ms'],'after_pts':a['pts'],'before_pts':b['pts'],'wall_ms':b['wall_ms']} for a,b in sorted(zip(selected,selected[1:]),key=lambda pair:pair[1]['mono_ms']-pair[0]['mono_ms'],reverse=True)[:5]]
    delays={}
    for a,b in [('T1','T2'),('T3','T4'),('T3','T5')]:
        delays[f'{a}_{b}_ms']=stats([streams[b][k]['mono_ms']-streams[a][k]['mono_ms'] for k in cohort & streams[a].keys() & streams[b].keys()])
    missing=sorted(cohort-streams['T4'].keys())
    result={'phase':phase,'motion':motion,'host_window_ms':[start,end],'host_window_s':(end-start)/1000,'stages':stages,'local_delays':delays,'sent_without_decode':len(missing),'missing_decode_first20':missing[:20],'host_epochs':max(r['key'][0] for r in h)+1,'client_epochs':max(r['key'][0] for r in c)+1,'old_t5_collapsed_by_decoder_batches':old,'limits':['T5 is UI handoff, not GPU present','Times have millisecond resolution','No cross-machine delay computed without clock calibration','Five seconds excluded at each end of motion']}
    arrivals=[v for v in c if v['stage']=='T3' and v['key'] in cohort]
    best=[]; i=0
    for j,row in enumerate(arrivals):
        while row['mono_ms']-arrivals[i]['mono_ms']>1: i+=1
        if j-i+1>len(best): best=arrivals[i:j+1]
    result['largest_arrival_burst']={'frames_within_1ms':len(best), 'first_pts':best[0]['pts'], 'last_pts':best[-1]['pts'], 'all_decoded':all(v['key'] in streams['T4'] for v in best), 'first_wall_ms':best[0]['wall_ms']}
    (root/f'{phase}-analysis.json').write_text(json.dumps(result,indent=2)+'\n')
    return result

if __name__=='__main__':
    p=argparse.ArgumentParser();p.add_argument('root',type=Path);p.add_argument('phase');p.add_argument('--old-t5',action='store_true');a=p.parse_args()
    print(json.dumps(analyze(a.root,a.phase,a.old_t5),indent=2))
