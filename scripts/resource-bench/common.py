"""The steps the resource benchmarks share. Each platform script subclasses Bench.

After a baseline with the app quit, Bench measures each setting in turn. A setting is a pair:
- screenshots and resident OCR: off, screenshots only, both, or OCR only;
- a plugin level: none, Focus, or Focus with its island (on systems that have the island).
By default it measures everything off, screenshots, screenshots with OCR, Focus, and Focus with
its island; plugins are measured with screenshots and OCR off. BENCH_ONLY can choose other pairs.
Each setting starts the app fresh, then has a warm-up, a phase with the main window open and a
phase with it closed. With everything off, it also measures the main window open but covered by
other windows.

The app runs on the user's own data. Bench changes settings in the app's databases while the
app is not running. It saves the original values to run/original_settings.json first and puts
them back at the end. If the run stops before that, `<script> restore` puts them back.

During the run the screenshot interval is 30 s, the app takes a screenshot when the app in
front changes, closing the main window keeps the app in the tray, and scheduled OCR and
scheduled AI summaries are off. A fake user switches between a text editor, a file manager
folder and a calculator, types into the editor and moves the mouse. Its windows stay on the
left of the screen and the main window on the right, so the open main window is not covered.
The editor's files start full of text, so each screenshot of the editor holds the same amount
of text. One setting takes about 9 minutes. There are two rounds by default; the second round
measures the settings in reverse order.

Writes samples.csv (one row per process per sample) and phases.json to run/;
`python analyze.py` then writes summary.json, aggregate.json and diffs.json there.
Env: BENCH_SCALE=0.1 shortens every phase (smoke test). BENCH_ROUNDS sets the number of
rounds (default 2). BENCH_ONLY=off/none,shots_ocr/focus measures those settings instead.
BENCH_OUT sets the output folder (default run/).
"""
import csv, glob, json, os, sqlite3, sys, time

import psutil

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.environ.get('BENCH_OUT', os.path.join(HERE, 'run'))
DOCS = os.path.join(HERE, 'docs')

S = float(os.environ.get('BENCH_SCALE', '1'))
# The warm-up is longer than the 60 s before the first OCR pass. A phase holds three OCR passes.
# The memory drops about 30 s after the window closes on Windows, and 60 to 90 s after on macOS.
BASELINE, WARMUP, MEASURE, SETTLE = 120 * S, 90 * S, 180 * S, 90 * S
WARMUP_MAX = 900 * S         # with OCR on, the warm-up goes on while screenshots wait for OCR
BACKLOG_OK = 3               # this many waiting screenshots end the warm-up
BACKLOG_LIMIT = 100          # more waiting screenshots than this stop the run before it starts
ROUNDS = int(os.environ.get('BENCH_ROUNDS', '2'))
TICK, SLOW = 2.0, 5          # processes every 2 s; GPU, system processes and power every 5th tick

# name -> (screenshots, resident OCR)
SWITCHES = {'off': (False, False), 'shots': (True, False), 'shots_ocr': (True, True), 'ocr': (False, True)}
FOCUS = 'hindsight-focus'
# Kept for the whole run: every setting gets the same screenshot rate and no scheduled work,
# and closing the main window keeps the app running in the tray
FIXED = {'$.captureIntervalSeconds': 30, '$.screenshotOnSwitch': True, '$.minimizeToTray': True,
         '$.memoryOcrDailyTimes': [], '$.memoryOcrDailyAt': None, '$.ai.autoSummary': False}
SAVED = ('$.screenshotEnabled', '$.memoryOcrResident', *FIXED)
# The window and tray icon were called hindsight before the rename
MAIN_TITLES = ('Backglance', 'hindsight')
# The OCR model in use, in <data folder>/ai/ocr/
OCR_MODEL = 'pp-ocrv6-small'

WORDS = ('the quick brown fox jumps over the lazy dog while a small team reviews the weekly plan '
         'budget numbers look fine but the release date may move by two days so we write notes '
         'meeting at three about the new design draft and the open questions from last sprint').split()


def log(*a):
    print(time.strftime('%H:%M:%S'), *a, flush=True)


def newest(pattern):
    # With several accounts on one computer, the database in use is the one written last
    return max(glob.glob(pattern), key=os.path.getmtime)


def ro(path):
    return sqlite3.connect(f'file:{path}?mode=ro', uri=True)


def json_path(data, path):
    """The value at a `$.a.b` path of a JSON object; KeyError if it is missing."""
    for key in path[2:].split('.'):
        data = data[key]
    return data


def on_battery():
    b = psutil.sensors_battery()
    return b is not None and not b.power_plugged


def prepare_docs():
    os.makedirs(os.path.join(DOCS, 'hs-bench-files'), exist_ok=True)
    page = '\n'.join(' '.join(WORDS[(i * 7 + j) % len(WORDS)] for j in range(14)) for i in range(400))
    for name in ('hs-bench-a.txt', 'hs-bench-b.txt'):
        with open(os.path.join(DOCS, name), 'w', encoding='utf-8') as f:
            f.write(page + '\n')
    for i in range(5):
        with open(os.path.join(DOCS, 'hs-bench-files', f'note-{i}.txt'), 'w') as f:
            f.write('bench file\n')


class Bench:
    """One benchmark run. A subclass gives the platform's parts: the attributes below and the
    methods that raise NotImplementedError."""
    PLUGIN_LEVELS = ('none', 'focus', 'focus_island')
    # The platform's own CSV columns, after the shared ones
    EXTRA_FIELDS = ()
    # The OCR runtime library in <data folder>/ai/runtime/; empty where the system recognizes text
    OCR_RUNTIME = ''

    def __init__(self, data):
        self.data = data
        self.db = newest(os.path.join(data, 'hindsight.*.sqlite'))
        self.memdb = newest(os.path.join(data, 'hindsight-memory.*.sqlite'))
        self.focus_db = os.path.join(data, 'plugins', FOCUS, 'data.sqlite')
        self.original = os.path.join(OUT, 'original_settings.json')
        plan = [(s, p) for p in self.PLUGIN_LEVELS for s in SWITCHES if s != 'ocr' or p == 'none']
        only = os.environ.get('BENCH_ONLY')
        self.plan = ([x for x in plan if '/'.join(x) in only.split(',')] if only
                     else [(s, p) for s, p in plan if s == 'off' or p == 'none' and s != 'ocr'])
        self.act = None
        self.phases = []
        self._shot_dir = None

    # ── platform parts ──

    def processes(self):
        """[(psutil process, role)] for the app and everything it started; main pid or None."""
        raise NotImplementedError

    def measure(self, proc):
        """The CSV values of one process: cpu_s, footprint, resident, disk_r, disk_w, start and
        EXTRA_FIELDS; None if the process is gone."""
        raise NotImplementedError

    def gpu_per_pid(self, pids):
        """{pid: GPU %} since the last call, or None when the platform cannot tell."""
        raise NotImplementedError

    def system_cpu(self):
        """[(role, cumulative CPU seconds)] of the system processes that draw the screen."""
        raise NotImplementedError

    def launch(self):
        """Starts the app as a user would and returns its main pid once the main window shows."""
        raise NotImplementedError

    def arrange(self, main):
        """Moves the main window to the right edge of the screen; returns the rectangle
        (x, y, width, height) left of it for the fake user's windows."""
        raise NotImplementedError

    def close_window(self, main):
        raise NotImplementedError

    def quit(self):
        """Ends the app and waits until it is gone; does nothing if it is not running."""
        raise NotImplementedError

    def start_activity(self):
        """Starts the fake user: a thread with `rect`, `cover`, `stop`, `join` and `cleanup`."""
        raise NotImplementedError

    def check(self):
        """Exits with a message when this computer cannot run the benchmark."""

    # ── the app's data ──

    def running(self):
        return self.processes()[1] is not None

    def read_settings(self):
        con = ro(self.db)
        data = json.loads(con.execute('SELECT data FROM settings_store WHERE id = 1').fetchone()[0])
        con.close()
        return data

    def patch_settings(self, values, remove=()):
        """Sets each `$.a.b` path to its value and deletes the paths in `remove`."""
        assert not self.running(), 'Backglance must not be running'
        con = sqlite3.connect(self.db)
        for path, v in values.items():
            con.execute('UPDATE settings_store SET data = json_set(data, ?, json(?)) WHERE id = 1',
                        (path, json.dumps(v)))
        for path in remove:
            con.execute('UPDATE settings_store SET data = json_remove(data, ?) WHERE id = 1', (path,))
        con.commit()
        con.close()

    def read_plugins(self):
        """{plugin id: enabled}, and Focus's two values this script changes (None if never saved)."""
        con = ro(self.db)
        enabled = {i: bool(e) for i, e in con.execute('SELECT id, enabled FROM plugins')}
        con.close()
        focus = {'minimizeToIsland': None, 'quit': None}
        if os.path.exists(self.focus_db):
            con = ro(self.focus_db)
            try:
                kv = dict(con.execute("SELECT key, value FROM kv WHERE key IN ('settings', 'quit')"))
            except sqlite3.OperationalError:          # Focus has not made its table yet
                kv = {}
            con.close()
            if 'settings' in kv:
                focus['minimizeToIsland'] = json.loads(kv['settings']).get('minimizeToIsland')
            if 'quit' in kv:
                focus['quit'] = json.loads(kv['quit'])
        return enabled, focus

    def write_focus(self, island, quit):
        """Sets Focus's "minimize to island" setting and whether the user quit Focus, in the
        database Focus keeps for itself. Focus shows its island only when the first is on and
        the second is off."""
        con = sqlite3.connect(self.focus_db)
        # The same table Focus makes when it starts
        con.execute('CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, version INTEGER NOT NULL)')
        con.execute("INSERT OR IGNORE INTO kv VALUES ('settings', '{}', 0)")
        con.execute("UPDATE kv SET value = json_set(value, '$.minimizeToIsland', json(?)) WHERE key = 'settings'",
                    (json.dumps(island),))
        con.execute("INSERT INTO kv VALUES ('quit', ?, 0) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    (json.dumps(quit),))
        con.commit()
        con.close()

    def apply_setting(self, switches, plugins):
        shots, ocr = SWITCHES[switches]
        self.patch_settings({'$.screenshotEnabled': shots, '$.memoryOcrResident': ocr})
        con = sqlite3.connect(self.db)
        # Focus alone, or no plugin at all
        con.execute('UPDATE plugins SET enabled = CASE WHEN id = ? THEN 1 ELSE 0 END',
                    (FOCUS if plugins != 'none' else None,))
        con.commit()
        con.close()
        if plugins != 'none':
            self.write_focus(island=plugins == 'focus_island', quit=False)

    def save_original(self, was_running):
        data = self.read_settings()
        settings, absent = {}, []
        for path in SAVED:
            try:
                settings[path] = json_path(data, path)
            except KeyError:
                absent.append(path)
        enabled, focus = self.read_plugins()
        with open(self.original, 'w') as f:
            json.dump({'settings': settings, 'absent': absent, 'plugins': enabled, 'focus': focus,
                       'was_running': was_running}, f, indent=1)

    def put_back(self):
        """Writes back what save_original saved; returns whether the app was running."""
        with open(self.original) as f:
            o = json.load(f)
        self.patch_settings(o['settings'], o['absent'])
        con = sqlite3.connect(self.db)
        con.executemany('UPDATE plugins SET enabled = ? WHERE id = ?',
                        [(int(e), i) for i, e in o['plugins'].items()])
        con.commit()
        con.close()
        if FOCUS in o['plugins']:
            self.write_focus(bool(o['focus']['minimizeToIsland']), bool(o['focus']['quit']))
        os.replace(self.original, self.original.replace('.json', '.restored.json'))
        return o['was_running']

    def pending(self):
        """Screenshots waiting for OCR."""
        con = ro(self.memdb)
        n = con.execute('SELECT count(*) FROM frames WHERE ocr_state = 0').fetchone()[0]
        con.close()
        return n

    def counts(self):
        """Screenshot files on disk and OCR frame states, read only."""
        if self._shot_dir is None:
            self._shot_dir = self.read_settings().get('screenshotPath') or os.path.join(self.data, 'screenshots')
        shots = sum(len(fs) for _, _, fs in os.walk(self._shot_dir))
        con = ro(self.memdb)
        states = dict(con.execute('SELECT ocr_state, count(*) FROM frames GROUP BY ocr_state').fetchall())
        con.close()
        return {'shots': shots, 'ocr_done': states.get(1, 0), 'ocr_pending': states.get(0, 0)}

    # ── running ──

    def sample(self, state, secs, switches='', plugins='', rnd=0, backlog=False):
        """Samples for `secs`. With `backlog`, goes on until at most BACKLOG_OK screenshots
        wait for OCR, or WARMUP_MAX has passed."""
        phase = '_'.join(x for x in (state, switches, plugins, rnd and f'r{rnd}') if x)
        log(f'phase {phase} ({secs:.0f} s)')
        start, c0 = time.time(), self.counts()
        n = unplugged = 0
        while True:
            now = time.time()
            if now - start >= secs and (not backlog or now - start >= WARMUP_MAX
                                        or n % SLOW == 0 and self.pending() <= BACKLOG_OK):
                break
            procs, _ = self.processes()
            slow = n % SLOW == 0
            gpu = self.gpu_per_pid([p.pid for p, _ in procs]) if slow else None
            for p, role in procs:
                values = self.measure(p)
                if values is None:
                    continue
                self.writer.writerow({'t': f'{now:.3f}', 'phase': phase, 'pid': p.pid, 'role': role, **values,
                                      'gpu_pct': gpu.get(p.pid, 0) if gpu is not None else ''})
            if slow:
                for role, cpu in self.system_cpu():
                    self.writer.writerow({'t': f'{now:.3f}', 'phase': phase, 'pid': 0, 'role': role, 'cpu_s': cpu})
                unplugged += on_battery()
            n += 1
            time.sleep(max(0, start + n * TICK - time.time()))
        c1 = self.counts()
        if backlog and c1['ocr_pending'] > BACKLOG_OK:
            log(f'warning: {c1["ocr_pending"]} screenshots still wait for OCR after the warm-up')
        self.phases.append({'phase': phase, 'state': state, 'switches': switches, 'plugins': plugins,
                            'round': rnd, 'start': start, 'end': time.time(),
                            **{k: c1[k] - c0[k] for k in ('shots', 'ocr_done')},
                            'ocr_pending_end': c1['ocr_pending'], 'on_battery_ticks': unplugged,
                            'window_rect': self.act.rect})
        # Written after every phase, so a run that stops keeps what it measured
        self.file.flush()
        with open(os.path.join(OUT, 'phases.json'), 'w') as f:
            json.dump(self.phases, f, indent=1)

    def setting(self, switches, plugins, rnd):
        self.apply_setting(switches, plugins)
        main = self.launch()
        self.act.rect = self.arrange(main)
        log(switches, plugins, f'round {rnd}', 'launched', main)
        at = dict(switches=switches, plugins=plugins, rnd=rnd)
        self.sample('warmup', WARMUP, backlog=SWITCHES[switches][1], **at)
        self.sample('open', MEASURE, **at)
        if (switches, plugins) == ('off', 'none'):
            # The fake user's windows are maximized from their next switch on
            self.act.cover = True
            self.sample('cover_settle', SETTLE, **at)
            self.sample('covered', MEASURE, **at)
            self.act.cover = False
        self.close_window(main)
        self.sample('settle', SETTLE, **at)
        self.sample('closed', MEASURE, **at)
        self.quit()

    def restore(self):
        """Puts back the settings saved in original_settings.json and reopens the app if it
        was running."""
        if not os.path.exists(self.original):
            sys.exit(f'{self.original} does not exist: nothing to put back')
        self.quit()
        if self.put_back():
            self.close_window(self.launch())     # it was running with its window closed
        log('restored')

    def preflight(self):
        """Exits with a message when the run could not finish or measure what it should."""
        if os.path.exists(self.original):
            sys.exit(f'{self.original} exists, so an earlier run did not put the settings back. '
                     f'Run "python {os.path.basename(sys.argv[0])} restore" first.')
        self.check()
        if FOCUS not in self.read_plugins()[0] and any(p != 'none' for _, p in self.plan):
            sys.exit('Focus is not installed. Install it, or leave out its settings with BENCH_ONLY.')
        if any(SWITCHES[s][1] for s, _ in self.plan):
            ai = os.path.join(self.data, 'ai')
            if self.OCR_RUNTIME and not (os.path.exists(os.path.join(ai, 'runtime', self.OCR_RUNTIME))
                                         and os.path.isdir(os.path.join(ai, 'ocr', OCR_MODEL))):
                sys.exit('The OCR components are not downloaded. Turn on OCR in the app once, then start again.')
            waiting = self.pending()
            if waiting > BACKLOG_LIMIT:
                sys.exit(f'{waiting} screenshots wait for OCR. Recognize them in the app first, then start again.')

    def main(self):
        if sys.argv[1:] == ['restore']:
            return self.restore()
        os.makedirs(OUT, exist_ok=True)
        self.preflight()
        prepare_docs()
        self.save_original(was_running=self.running())
        log('settings', [f'{s}/{p}' for s, p in self.plan], 'rounds', ROUNDS, 'scale', S)

        self.act = self.start_activity()
        fields = ['t', 'phase', 'pid', 'role', 'cpu_s', 'footprint', 'resident', *self.EXTRA_FIELDS,
                  'disk_r', 'disk_w', 'energy_nj', 'wakeups', 'start', 'gpu_ns', 'gpu_pct']
        self.file = open(os.path.join(OUT, 'samples.csv'), 'w', newline='')
        self.writer = csv.DictWriter(self.file, fieldnames=fields)
        self.writer.writeheader()
        try:
            self.quit()
            self.patch_settings(FIXED)
            self.sample('baseline', BASELINE)
            for rnd in range(1, ROUNDS + 1):
                for switches, plugins in (self.plan if rnd % 2 else self.plan[::-1]):
                    self.setting(switches, plugins, rnd)
        finally:
            self.file.close()
            self.act.stop.set()
            self.act.join(timeout=60)
            self.act.cleanup()
            self.restore()
