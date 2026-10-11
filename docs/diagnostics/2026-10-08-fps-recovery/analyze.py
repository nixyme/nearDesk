import json,datetime,collections,re,gzip,argparse
from pathlib import Path
parser=argparse.ArgumentParser()
parser.add_argument('host',type=Path)
parser.add_argument('client',type=Path)
parser.add_argument('report',type=Path,help='existing report containing motion_run, or stimulus-run.json')
parser.add_argument('--output',type=Path)
args=parser.parse_args()
def read(path):
    if path.suffix=='.gz':
        with gzip.open(path,'rt',encoding='utf-8-sig') as f:return f.read()
    return path.read_text(encoding='utf-8-sig')
metadata=json.loads(read(args.report));run=metadata.get('motion_run',metadata)
def stamp(s):
    return int(datetime.datetime.fromisoformat(re.sub(r'(\.\d{6})\d+',r'\1',s)).timestamp()*1000)
a,b=stamp(run['start'])+5000,stamp(run['end'])-5000
h=[json.loads(l) for l in read(args.host).splitlines()]
c=[json.loads(l) for l in read(args.client).splitlines()]
h=[v for v in h if a<=v['wall_ms']<b];pts={v['pts'] for v in h if v['stage']=='T2'}
# PTS resets when capture restarts. Select one receive episode, never join
# equal PTS from different sessions. The selected episode must cover every T2.
episodes=[[]];last=None
for v in c:
    if v['stage']=='T3':
        if last is not None and v['pts']<last:episodes.append([])
        last=v['pts']
    episodes[-1].append(v)
match=[len(pts & {v['pts'] for v in e if v['stage']=='T3'}) for e in episodes]
idx=max(range(len(match)),key=match.__getitem__)
c=[v for v in episodes[idx] if v['pts'] in pts]
r={'motion_run':run,'steady_window_host_wall_ms':[a,b],'duration_s':(b-a)/1000,'receive_episode':idx,'receive_episode_overlap':match,'frames':{},'fps':{},'latency_ms':{}}
for stage in ['T0','T1','T2','T3','T4','T5']:
    s=[v for v in h+c if v['stage']==stage];r['frames'][stage]=len(s);r['fps'][stage]=round(len(s)*1000/(b-a),3)
    if s and stage=='T5':
        bins=collections.Counter(x['mono_ms']//1000 for x in s);counts=[v for k,v in sorted(bins.items())[1:-1]]
        r['submit_complete_second_fps']={'min':min(counts),'median':sorted(counts)[len(counts)//2],'max':max(counts)}
for data,pairs in [(h,[('T0','T1'),('T1','T2')]),(c,[('T3','T4'),('T4','T5')])]:
    d=collections.defaultdict(dict)
    for v in data:d[v['pts']][v['stage']]=v['mono_ms']
    for x,y in pairs:
        s=sorted(v[y]-v[x] for v in d.values() if x in v and y in v)
        r['latency_ms'][x+'-'+y]={str(p):s[int((len(s)-1)*p/100)] for p in [50,95,99]}
r['unsubmitted_pts']=len(pts-{v['pts'] for v in c if v['stage']=='T5'})
if args.output:args.output.write_text(json.dumps(r,indent=2)+'\n')
print(json.dumps(r,indent=2))
