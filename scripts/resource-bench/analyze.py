#!/usr/bin/env python3
"""Summarize run/samples.csv: one block per phase, per role and in total.

When phases.json says which setting and round each phase belongs to (bench_win.py and
bench_linux.py write this), it also writes aggregate.json (each setting averaged over the rounds) and diffs.json
(how much turning on one switch changes the totals).
"""
import csv, json, os, sys
from collections import defaultdict

RUN = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), 'run')
rows = list(csv.DictReader(open(os.path.join(RUN, 'samples.csv'))))
phases = json.load(open(os.path.join(RUN, 'phases.json')))
MB = 2 ** 20

def num(v):
    return float(v) if v not in ('', None) else None

by_phase = defaultdict(list)
for r in rows:
    by_phase[r['phase']].append(r)

def counter_total(rs, field, roles=None):
    """Sum over pids of how much a cumulative counter grew between their first and
    last sample in the phase (a process that lives under 2 s is missed)."""
    first, last = {}, {}
    for r in rs:
        if roles and r['role'] not in roles:
            continue
        v = num(r[field])
        if v is None:
            continue
        p = (r['pid'], r['role'])
        first.setdefault(p, v)
        last[p] = v
    return sum(last[p] - v0 for p, v0 in first.items())

# bench_win.py writes a commit column and bench_linux.py a pss column; on those two systems every
# non-system role is Hindsight's
WIN = 'commit' in rows[0]
LINUX = 'pss' in rows[0]
HS = ({r['role'] for r in rows if not r['role'].startswith('sys_')} if WIN or LINUX
      else {'main', 'ocr_worker', 'webkit_WebContent', 'webkit_GPU', 'webkit_Networking'})
# Any other role, such as the local AI engine, makes the phase's totals larger than the settings explain
KNOWN = lambda role: role in ('main', 'ocr_worker') or role.startswith(('webview_', 'webkit_'))

out = {}
for ph in phases:
    name, rs = ph['phase'], by_phase[ph['phase']]
    dur = ph['end'] - ph['start']
    hs = [r for r in rs if r['role'] in HS]
    ticks = sorted({r['t'] for r in hs})
    # memory: total footprint per tick, and per role
    per_tick = defaultdict(float)
    role_mem = defaultdict(list)
    tick_role = defaultdict(lambda: defaultdict(float))
    tick_count = defaultdict(lambda: defaultdict(int))
    for r in hs:
        per_tick[r['t']] += num(r['footprint'])
        tick_role[r['t']][r['role']] += num(r['footprint'])
        tick_count[r['t']][r['role']] += 1
    for t in ticks:
        for role in HS:
            role_mem[role].append(tick_role[t].get(role, 0.0))
    mem = list(per_tick.values())
    procs_max = defaultdict(int)
    for counts in tick_count.values():
        for role, c in counts.items():
            procs_max[role] = max(procs_max[role], c)
    ocr_pids = {r['pid'] for r in hs if r['role'] == 'ocr_worker'}
    ocr_ticks = sum(1 for t in ticks if tick_count[t].get('ocr_worker'))
    # CPU per role over the phase, and peak 2 s total
    cpu_role = {role: counter_total(hs, 'cpu_s', {role}) / dur * 100 for role in HS}
    series = defaultdict(dict)
    for r in hs:
        series[(r['pid'], r['role'])][float(r['t'])] = num(r['cpu_s'])
    tick_cpu = defaultdict(float)
    for s in series.values():
        ts = sorted(s)
        for a, b in zip(ts, ts[1:]):
            tick_cpu[b] += (s[b] - s[a]) / (b - a) * 100
    peaks = sorted(tick_cpu.values())
    if WIN or LINUX:
        # gpu_pct is already a rate over the last 10 s: sum over processes per tick, then average.
        # It is empty where the GPU driver does not report per process
        tick_gpu = defaultdict(float)
        for r in hs:
            if r['gpu_pct'] != '':
                tick_gpu[r['t']] += num(r['gpu_pct'])
        gpu = sum(tick_gpu.values()) / len(tick_gpu) if tick_gpu else None
    else:
        gpu = counter_total([r for r in hs if r['gpu_ns'] != ''], 'gpu_ns') / 1e9 / dur * 100
    energy_mw = counter_total(hs, 'energy_nj') / 1e6 / dur
    disk_w = counter_total(hs, 'disk_w') / MB / dur * 3600
    disk_r = counter_total(hs, 'disk_r') / MB / dur * 3600
    wake = counter_total(hs, 'wakeups') / dur
    sysr = [r for r in rs if r['role'].startswith('sys_')]
    ws = counter_total(sysr, 'cpu_s', {'sys_WindowServer'}) / dur * 100
    rp = counter_total(sysr, 'cpu_s', {'sys_replayd'}) / dur * 100
    gu = [num(r['gpu_ns']) for r in sysr if r['role'] == 'sys_gpu_util' and r['gpu_ns'] != '']
    out[name] = {
        'dur_s': round(dur),
        'mem_mb_mean': round(sum(mem) / len(mem) / MB, 1) if mem else 0,
        'mem_mb_max': round(max(mem) / MB, 1) if mem else 0,
        'mem_by_role_mb': {k: round(sum(v) / len(v) / MB, 1) for k, v in role_mem.items() if v and max(v) > 0},
        'procs_max_by_role': dict(procs_max),
        'cpu_pct': round(sum(cpu_role.values()), 2),
        'cpu_by_role_pct': {k: round(v, 2) for k, v in cpu_role.items() if v > 0},
        'cpu_peak_2s_pct': round(peaks[-1], 1) if peaks else 0,
        'cpu_p95_2s_pct': round(peaks[int(len(peaks) * 0.95) - 1], 1) if peaks else 0,
        'gpu_pct': round(gpu, 2) if gpu is not None else None,
        'energy_mw': round(energy_mw, 1),
        'disk_write_mb_per_h': round(disk_w, 1),
        'disk_read_mb_per_h': round(disk_r, 1),
        'wakeups_per_s': round(wake, 1),
        'sys_windowserver_cpu_pct': round(ws, 2),
        'sys_replayd_cpu_pct': round(rp, 2),
        'sys_gpu_util_mean_pct': round(sum(gu) / len(gu), 1) if gu else None,
        'screenshots': ph['shots'], 'ocr_done': ph['ocr_done'], 'ocr_pending_end': ph['ocr_pending_end'],
        'ocr_worker_starts': len(ocr_pids),
        'ocr_worker_alive_s': round(ocr_ticks / len(ticks) * dur) if ticks else 0,
        'other_roles': sorted(r for r in procs_max if not KNOWN(r)),
    }
    if WIN or LINUX:
        # No energy or wakeup counters. Windows adds commit and dwm, Linux adds PSS and the
        # compositor; dwm and the compositor stand in for WindowServer
        extra, system = ('commit', 'sys_dwm') if WIN else ('pss', 'sys_compositor')
        per_tick_extra = defaultdict(float)
        for r in hs:
            per_tick_extra[r['t']] += num(r[extra])
        for k in ('energy_mw', 'wakeups_per_s', 'sys_windowserver_cpu_pct', 'sys_replayd_cpu_pct',
                  'sys_gpu_util_mean_pct'):
            del out[name][k]
        out[name][extra + '_mb_mean'] = (round(sum(per_tick_extra.values()) / len(per_tick_extra) / MB, 1)
                                         if per_tick_extra else 0)
        out[name][system + '_cpu_pct'] = round(counter_total(sysr, 'cpu_s', {system}) / dur * 100, 2)
    for k in ('on_battery_ticks', 'window_rect'):
        if k in ph:
            out[name][k] = ph[k]

json.dump(out, open(os.path.join(RUN, 'summary.json'), 'w'), indent=1, ensure_ascii=False)
for k, v in out.items():
    print(k, json.dumps(v, ensure_ascii=False))

# ── over the rounds ──

if not all('state' in ph for ph in phases):
    sys.exit()

TOTALS = ('mem_mb_mean', 'cpu_pct', 'gpu_pct')

def mean(values):
    return round(sum(values) / len(values), 2)

def average(blocks):
    """Mean of each number over the rounds, per role for the per-role fields, and how far apart
    the rounds are for the three totals."""
    avg = {'rounds': len(blocks)}
    for k, v in blocks[0].items():
        if isinstance(v, (int, float)) and not isinstance(v, bool):
            avg[k] = mean([b[k] or 0 for b in blocks])
        elif isinstance(v, dict):
            keys = {x for b in blocks for x in b[k]}
            avg[k] = {x: mean([b[k].get(x, 0) for b in blocks]) for x in sorted(keys)}
    avg['other_roles'] = sorted({r for b in blocks for r in b['other_roles']})
    for k in TOTALS:
        values = [b[k] for b in blocks if b[k] is not None]
        if values:
            avg[k + '_spread'] = round(max(values) - min(values), 2)
    return avg

def change(before, after):
    """How much each total grew from `before` to `after`; GPU only where both have it."""
    return {k: round(after[k] - before[k], 2) for k in TOTALS if k in before and k in after}

def cell(v, spec):
    return '-' if v is None else format(v, spec)

groups = defaultdict(list)
for ph in phases:
    if ph['state'] in ('open', 'covered', 'closed'):
        groups[(ph['state'], ph['switches'], ph['plugins'])].append(out[ph['phase']])
agg = {'/'.join(k): average(v) for k, v in groups.items()}
json.dump(agg, open(os.path.join(RUN, 'aggregate.json'), 'w'), indent=1, ensure_ascii=False)

# Each pair differs in one thing: (what is turned on, setting before, setting after)
PAIRS = ([('screenshots', ('off', p), ('shots', p)) for p in ('none', 'focus', 'focus_island')]
         + [('OCR with screenshots', ('shots', p), ('shots_ocr', p)) for p in ('none', 'focus', 'focus_island')]
         + [('OCR without screenshots', ('off', 'none'), ('ocr', 'none'))]
         + [('Focus', (s, 'none'), (s, 'focus')) for s in ('off', 'shots', 'shots_ocr')]
         + [('island', (s, 'focus'), (s, 'focus_island')) for s in ('off', 'shots', 'shots_ocr')])
diffs = []
for state in ('open', 'closed'):
    for what, a, b in PAIRS:
        ka, kb = '/'.join((state, *a)), '/'.join((state, *b))
        if ka in agg and kb in agg:
            diffs.append({'change': what, 'state': state, 'from': '/'.join(a), 'to': '/'.join(b),
                          **change(agg[ka], agg[kb])})
if 'open/off/none' in agg and 'covered/off/none' in agg:
    diffs.append({'change': 'main window covered', 'state': 'open', 'from': 'off/none', 'to': 'off/none',
                  **change(agg['open/off/none'], agg['covered/off/none'])})
json.dump(diffs, open(os.path.join(RUN, 'diffs.json'), 'w'), indent=1, ensure_ascii=False)

print('\nsetting                       MB mean (spread)  MB max   CPU % (spread)  GPU %  rounds')
for k, v in agg.items():
    print(f"{k:<29} {v['mem_mb_mean']:7.1f} ({v['mem_mb_mean_spread']:5.1f})  {v['mem_mb_max']:6.1f}"
          f"  {v['cpu_pct']:5.2f} ({v['cpu_pct_spread']:4.2f})   {cell(v.get('gpu_pct'), '5.2f'):>5}  {v['rounds']}"
          + (f"  other: {', '.join(v['other_roles'])}" if v['other_roles'] else ''))
print('\nturning on                window  from              MB      CPU %   GPU %')
for d in diffs:
    print(f"{d['change']:<25} {d['state']:<7} {d['from']:<16} {d['mem_mb_mean']:+7.1f} {d['cpu_pct']:+7.2f}"
          f" {cell(d.get('gpu_pct'), '+7.2f'):>7}")
