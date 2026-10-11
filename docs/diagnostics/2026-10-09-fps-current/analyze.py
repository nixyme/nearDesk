"""Recompute fixed windows; join only the one new-client capture episode."""
import collections
import datetime as dt
import gzip
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent

def read(name):
    with gzip.open(ROOT / name, 'rt') as f:
        return [json.loads(line) for line in f if line.strip()]

def stamp(time):
    return int(dt.datetime.fromisoformat('2026-10-09T' + time + '+08:00').timestamp() * 1000)

def quantiles(values):
    v = sorted(values)
    return {str(p): v[int((len(v) - 1) * p / 100)] for p in (50, 95, 99, 100)} if v else {}

def stats(host, client, start, end, join_client=False):
    a, b = stamp(start), stamp(end)
    h = [v for v in host if a <= v['wall_ms'] < b]
    sent = [v for v in h if v['stage'] == 'T2']
    pts = {v['pts'] for v in sent}
    c = []
    if join_client:
        # The new-client window has no capture/PTS reset. The client trace contains
        # only this connection, so matching timestamps cannot cross sessions.
        assert len(pts) == len(sent)
        assert all(y['pts'] > x['pts'] for x, y in zip(sent, sent[1:]))
        arrived = [v for v in client if v['stage'] == 'T3']
        assert all(y['pts'] > x['pts'] for x, y in zip(arrived, arrived[1:]))
        c = [v for v in client if v['pts'] in pts]
    result = {'host_window': [start, end], 'seconds': (b-a)/1000, 'frames': {}, 'fps': {}}
    for stage in ('T0', 'T1', 'T2', 'T3', 'T4', 'T5'):
        values = [v for v in h+c if v['stage'] == stage]
        if not values:
            continue
        result['frames'][stage] = len(values)
        result['fps'][stage] = len(values)*1000/(b-a)
        if stage in ('T2', 'T5'):
            bins = collections.Counter(v['wall_ms']//1000 for v in values)
            seconds = range(a//1000, b//1000) if stage == 'T2' else range(min(bins)+1, max(bins))
            result[stage+'_per_second'] = {dt.datetime.fromtimestamp(t, dt.timezone(dt.timedelta(hours=8))).strftime('%H:%M:%S'): bins[t] for t in seconds}
            result[stage+'_largest_gap_ms'] = max(y['mono_ms']-x['mono_ms'] for x,y in zip(values, values[1:]))
    if join_client:
        result['stage_latency_ms'] = {}
        for values, pairs in [(h, [('T0','T1'), ('T1','T2')]), (c, [('T3','T4'), ('T4','T5')])]:
            indexed = collections.defaultdict(dict)
            for v in values:
                assert v['stage'] not in indexed[v['pts']]
                indexed[v['pts']][v['stage']] = v['mono_ms']
            for x,y in pairs:
                result['stage_latency_ms'][x+'-'+y] = quantiles([v[y]-v[x] for v in indexed.values() if x in v and y in v])
        result['sent_without_submit'] = len(pts-{v['pts'] for v in c if v['stage']=='T5'})
    return result

host, client = read('host.jsonl.gz'), read('client.jsonl.gz')
report = {
    'desktop_uncontrolled': stats(host, client, '22:44:30', '22:44:47'),
    'old_client_motion': stats(host, client, '22:45:38', '22:46:08'),
    'fixed_client_motion': stats(host, client, '22:46:28', '22:46:58', True),
    'fixed_client_after_delay_recovery': stats(host, client, '22:46:42', '22:47:07', True),
}
print(json.dumps(report, indent=2))
