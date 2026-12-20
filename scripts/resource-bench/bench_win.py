#!/usr/bin/env python3
"""Resource benchmark for the installed Backglance (Windows only).

After a baseline with the app quit, it measures each setting in turn. A setting is a pair:
- screenshots and resident OCR: off, screenshots only, both, or OCR only;
- plugins: none, Focus, or Focus with its island.
OCR only is measured without plugins. Each setting starts the app fresh, then has a warm-up,
a phase with the main window open and a phase with it closed. With everything off, it also
measures the main window open but covered by other windows.

The app runs on the user's own data. The script quits the app through its tray menu and
changes settings in its databases while it is not running. It saves the original values to
run/original_settings.json first and puts them back at the end. If the run stops before that,
`python bench_win.py restore` puts them back.

During the run the screenshot interval is 30 s, the app takes a screenshot when the app in
front changes, closing the main window keeps the app in the tray, and scheduled OCR and
scheduled AI summaries are off. A background thread fakes
a user: it switches between Notepad, an Explorer folder and Calculator, types into Notepad and
moves the mouse. Its windows stay on the left of the screen and the main window on the right,
so the open main window is not covered. The Notepad files start full of text, so each
screenshot of Notepad holds the same amount of text.
Do not use the computer during the run. Two rounds take about 4.5 hours; the second round
measures the settings in reverse order.

    uv run --with psutil --with pywin32 --with uiautomation python bench_win.py

Writes samples.csv (one row per process per sample) and phases.json to run/;
`python analyze.py` then writes summary.json, aggregate.json and diffs.json there.
Memory (footprint) is the private working set, Task Manager's "Memory" column;
commit holds private bytes. Windows has no per-process energy counter, so
energy_nj stays empty. GPU is the summed utilization of the process's GPU engines.
Env: BENCH_SCALE=0.1 shortens every phase (smoke test). BENCH_ROUNDS sets the number of
rounds (default 2). BENCH_ONLY=off/none,shots_ocr/focus_island measures only those settings.
"""
import csv, ctypes, functools, glob, json, os, random, re, sqlite3, subprocess, sys, threading, time
from collections import defaultdict
from ctypes import wintypes

import psutil
import uiautomation as auto
import win32pdh

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.environ.get('BENCH_OUT', os.path.join(HERE, 'run'))
ORIGINAL = os.path.join(OUT, 'original_settings.json')
# An install from before the rename keeps its old folder when it updates
APP = next((p for p in (os.path.expandvars(rf'%LOCALAPPDATA%\{folder}\hindsight.exe')
                        for folder in ('Backglance', 'hindsight'))
            if os.path.exists(p)),
           os.path.expandvars(r'%LOCALAPPDATA%\Backglance\hindsight.exe'))
DATA = os.path.expandvars(r'%APPDATA%\Hindsight')
# With several accounts on one computer, the database in use is the one written last
newest = lambda pattern: max(glob.glob(pattern), key=os.path.getmtime)
DB = newest(DATA + r'\hindsight.*.sqlite')
MEMDB = newest(DATA + r'\hindsight-memory.*.sqlite')
FOCUS = 'hindsight-focus'
FOCUS_DB = os.path.join(DATA, 'plugins', FOCUS, 'data.sqlite')
DOCS = os.path.join(HERE, 'docs')
# The window and tray icon were called hindsight before the rename
MAIN_TITLES = ('Backglance', 'hindsight')

S = float(os.environ.get('BENCH_SCALE', '1'))
BASELINE, WARMUP, MEASURE, SETTLE = 300 * S, 120 * S, 300 * S, 30 * S
WARMUP_MAX = 900 * S         # with OCR on, the warm-up goes on while screenshots wait for OCR
BACKLOG_OK = 3               # this many waiting screenshots end the warm-up
BACKLOG_LIMIT = 100          # more waiting screenshots than this stop the run before it starts
ROUNDS = int(os.environ.get('BENCH_ROUNDS', '2'))
TICK, SLOW = 2.0, 5          # processes every 2 s; GPU, dwm and power every 5th tick

# name -> (screenshots, resident OCR)
SWITCHES = {'off': (False, False), 'shots': (True, False), 'shots_ocr': (True, True), 'ocr': (False, True)}
PLUGIN_LEVELS = ('none', 'focus', 'focus_island')
PLAN = [(s, p) for p in PLUGIN_LEVELS for s in SWITCHES if s != 'ocr' or p == 'none']
if os.environ.get('BENCH_ONLY'):
    PLAN = [x for x in PLAN if '/'.join(x) in os.environ['BENCH_ONLY'].split(',')]
# Kept for the whole run: every setting gets the same screenshot rate and no scheduled work,
# and closing the main window keeps the app running in the tray
FIXED = {'$.captureIntervalSeconds': 30, '$.screenshotOnSwitch': True, '$.minimizeToTray': True,
         '$.memoryOcrDailyTimes': [], '$.memoryOcrDailyAt': None, '$.ai.autoSummary': False}
SAVED = ('$.screenshotEnabled', '$.memoryOcrResident', *FIXED)

user32 = ctypes.WinDLL('user32', use_last_error=True)
WM_CLOSE, WM_CHAR = 0x0010, 0x0102
SW_MAXIMIZE, SW_RESTORE = 3, 9
SWP_NOSIZE, SWP_NOZORDER, SWP_NOACTIVATE = 0x0001, 0x0004, 0x0010
ENUM_PROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
# Held by the fake user for each keystroke, mouse move and app switch, and by the
# tray, launch and close steps, so a switch cannot dismiss the tray menu.
UI = threading.Lock()


def log(*a):
    print(time.strftime('%H:%M:%S'), *a, flush=True)


# ── windows ──

def title(h):
    buf = ctypes.create_unicode_buffer(512)
    user32.GetWindowTextW(h, buf, 512)
    return buf.value


def class_name(h):
    buf = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(h, buf, 256)
    return buf.value


def top_windows():
    """[(hwnd, pid, class, title)] of visible top-level windows."""
    out = []

    def cb(h, _):
        if user32.IsWindowVisible(h):
            pid = wintypes.DWORD()
            user32.GetWindowThreadProcessId(h, ctypes.byref(pid))
            out.append((h, pid.value, class_name(h), title(h)))
        return True
    user32.EnumWindows(ENUM_PROC(cb), 0)
    return out


def child_windows(parent):
    out = []

    def cb(h, _):
        out.append(h)
        return True
    user32.EnumChildWindows(parent, ENUM_PROC(cb), 0)
    return out


def ctrl_s():
    with UI:
        for vk, up in ((0x11, 0), (0x53, 0), (0x53, 2), (0x11, 2)):
            user32.keybd_event(vk, 0, up, 0)
            time.sleep(0.05)                     # Notepad drops the chord without gaps


def activate(h):
    with UI:
        if user32.IsIconic(h):
            user32.ShowWindow(h, SW_RESTORE)
        # A background process may only take the foreground right after a key event.
        user32.keybd_event(0x12, 0, 0, 0)
        user32.keybd_event(0x12, 0, 2, 0)
        user32.SetForegroundWindow(h)


# ── fake user activity ──

WORDS = ('the quick brown fox jumps over the lazy dog while a small team reviews the weekly plan '
         'budget numbers look fine but the release date may move by two days so we write notes '
         'meeting at three about the new design draft and the open questions from last sprint').split()
CALC_TITLES = ('電卓', 'Calculator', '计算器', '小算盤')


class Activity(threading.Thread):
    """Notepad (type) → Explorer folder → Calculator → Notepad (type), until stopped.
    Characters are posted to the edit control of a Notepad window whose title starts
    with hs-bench, so they cannot land in another app. The mouse only moves.
    Each window it brings to the front goes to `rect` (x, y, width, height), or is
    maximized while `cover` is set."""

    def __init__(self):
        super().__init__(daemon=True)
        self.stop = threading.Event()
        self.w = self.on_line = 0
        self.rect, self.cover = None, False
        random.seed(42)
        self.before = {p.info['name'] for p in psutil.process_iter(['name'])}

    def idle(self, secs):
        """Waits, moving the mouse twice a second (keeps the idle timer at zero)."""
        end = time.time() + secs
        while time.time() < end and not self.stop.is_set():
            pt = wintypes.POINT()
            user32.GetCursorPos(ctypes.byref(pt))
            cx, cy = user32.GetSystemMetrics(0) // 2, user32.GetSystemMetrics(1) // 2
            dx = random.randint(-40, 40) + (cx - pt.x) // 20
            dy = random.randint(-30, 30) + (cy - pt.y) // 20
            with UI:
                user32.mouse_event(0x0001, dx, dy, 0, 0)  # MOUSEEVENTF_MOVE, relative
            time.sleep(0.5)

    def place(self, h):
        with UI:
            if self.cover:
                user32.ShowWindow(h, SW_MAXIMIZE)
            elif self.rect:
                if user32.IsZoomed(h):
                    user32.ShowWindow(h, SW_RESTORE)
                user32.SetWindowPos(h, 0, *self.rect, SWP_NOZORDER | SWP_NOACTIVATE)

    def show(self, match, launch):
        find = lambda: next((h for h, _, c, t in top_windows() if match(c, t)), None)
        h = find()
        if h is None:
            launch()
            for _ in range(20):
                time.sleep(0.5)
                h = find()
                if h:
                    break
        if h:
            activate(h)
            self.place(h)

    def notepad(self, name):
        path = os.path.join(DOCS, name)
        self.show(lambda c, t: c == 'Notepad' and t.lstrip('*').startswith('hs-bench'),
                  lambda: subprocess.Popen(['notepad.exe', path]))
        # Opening the file again switches Notepad to its tab.
        subprocess.Popen(['notepad.exe', path])
        self.idle(1.5)

    def editor(self):
        """The visible edit control of the foreground Notepad, if it shows our file."""
        h = user32.GetForegroundWindow()
        if class_name(h) != 'Notepad' or not title(h).lstrip('*').startswith('hs-bench'):
            return None
        return next((c for c in child_windows(h)
                     if class_name(c) == 'RichEditD2DPT' and user32.IsWindowVisible(c)), None)

    def type(self, secs):
        """Types words at about six characters a second, then saves."""
        end = time.time() + secs
        while time.time() < end and not self.stop.is_set():
            edit = self.editor()
            if not edit:
                self.idle(0.5)
                continue
            word = WORDS[self.w % len(WORDS)] + ' '
            self.w += 1
            for ch in word:
                with UI:
                    user32.PostMessageW(edit, WM_CHAR, ord(ch), 0)
                time.sleep(0.12 + random.random() * 0.08)
            self.on_line += 1
            if self.on_line == 12:
                user32.PostMessageW(edit, WM_CHAR, 13, 0)
                self.on_line = 0
            if random.random() < 0.3:
                self.idle(0.5)
        if self.editor():                         # only while our file is in front
            ctrl_s()

    def run(self):
        folder = os.path.join(DOCS, 'hs-bench-files')
        while not self.stop.is_set():
            self.notepad('hs-bench-a.txt')
            self.type(25)
            self.show(lambda c, t: c == 'CabinetWClass' and t.startswith('hs-bench-files'),
                      lambda: subprocess.Popen(['explorer.exe', folder]))
            self.idle(15)
            self.show(lambda c, t: c == 'ApplicationFrameWindow' and t in CALC_TITLES,
                      lambda: subprocess.Popen(['calc.exe']))
            self.idle(10)
            self.notepad('hs-bench-b.txt')
            self.type(20)

    def cleanup(self):
        """Save both files, then close the windows we opened; leave apps that were
        already running."""
        for name in ('hs-bench-a.txt', 'hs-bench-b.txt'):
            subprocess.Popen(['notepad.exe', os.path.join(DOCS, name)])
            time.sleep(1.5)
            if self.editor():
                ctrl_s()
                time.sleep(1)
        for h, _, c, t in top_windows():
            if (c == 'CabinetWClass' and t.startswith('hs-bench-files')
                    or c == 'ApplicationFrameWindow' and t in CALC_TITLES and 'CalculatorApp.exe' not in self.before
                    or c == 'Notepad' and 'Notepad.exe' not in self.before):
                user32.PostMessageW(h, WM_CLOSE, 0, 0)


def prepare_docs():
    os.makedirs(os.path.join(DOCS, 'hs-bench-files'), exist_ok=True)
    page = '\n'.join(' '.join(WORDS[(i * 7 + j) % len(WORDS)] for j in range(14)) for i in range(400))
    for name in ('hs-bench-a.txt', 'hs-bench-b.txt'):
        with open(os.path.join(DOCS, name), 'w', encoding='utf-8') as f:
            f.write(page + '\n')
    for i in range(5):
        with open(os.path.join(DOCS, 'hs-bench-files', f'note-{i}.txt'), 'w') as f:
            f.write('bench file\n')


# ── measuring ──

def role_of(p, main):
    if p.pid == main:
        return 'main'
    name, cmd = p.name().lower(), ' '.join(p.cmdline())
    if name == 'hindsight.exe':
        return 'ocr_worker' if '--ocr-worker' in cmd else 'hindsight_child'
    if name == 'msedgewebview2.exe':
        t = re.search(r'--type=(\S+)', cmd)
        u = re.search(r'--utility-sub-type=(\w+)', cmd)
        if not t:
            return 'webview_browser'
        if t.group(1) == 'utility' and u:
            return 'webview_' + u.group(1)       # network / storage
        return 'webview_' + t.group(1).replace('-process', '').replace('-handler', '')
    return name.removesuffix('.exe')


_roles = {}


def hindsight_procs():
    """[(process, role)] for the app and everything it started; main pid or None."""
    mains = [p for p in psutil.process_iter(['name', 'cmdline'])
             if p.info['name'] == 'hindsight.exe' and '--ocr-worker' not in (p.info['cmdline'] or [])]
    if not mains:
        return [], None
    main = mains[0]
    out = []
    for p in [main] + main.children(recursive=True):
        try:
            key = (p.pid, p.create_time())
            if key not in _roles:
                _roles[key] = role_of(p, main.pid)
            out.append((p, _roles[key]))
        except psutil.Error:
            pass
    return out, main.pid


class Gpu:
    def __init__(self):
        self.q = win32pdh.OpenQuery()
        self.c = win32pdh.AddEnglishCounter(self.q, r'\GPU Engine(*)\Utilization Percentage')
        win32pdh.CollectQueryData(self.q)

    def per_pid(self):
        """pid -> GPU % since the last call, summed over its engines."""
        win32pdh.CollectQueryData(self.q)
        out = defaultdict(float)
        for k, v in win32pdh.GetFormattedCounterArray(self.c, win32pdh.PDH_FMT_DOUBLE).items():
            m = re.match(r'pid_(\d+)_', k)
            if m:
                out[int(m.group(1))] += v
        return out


def dwm_cpu():
    return sum(sum(p.cpu_times()[:2]) for p in psutil.process_iter(['name']) if p.info['name'] == 'dwm.exe')


def on_battery():
    b = psutil.sensors_battery()
    return b is not None and not b.power_plugged


def ro(path):
    return sqlite3.connect(f'file:{path}?mode=ro', uri=True)


def pending():
    """Screenshots waiting for OCR."""
    con = ro(MEMDB)
    n = con.execute('SELECT count(*) FROM frames WHERE ocr_state = 0').fetchone()[0]
    con.close()
    return n


@functools.cache
def shot_dir():
    return read_settings().get('screenshotPath') or DATA + r'\screenshots'


def counts():
    """Screenshot files on disk and OCR frame states, read only."""
    shots = sum(len(fs) for _, _, fs in os.walk(shot_dir()))
    con = ro(MEMDB)
    states = dict(con.execute('SELECT ocr_state, count(*) FROM frames GROUP BY ocr_state').fetchall())
    con.close()
    return {'shots': shots, 'ocr_done': states.get(1, 0), 'ocr_pending': states.get(0, 0)}


# ── settings ──

def json_path(data, path):
    """The value at a `$.a.b` path of a JSON object; KeyError if it is missing."""
    for key in path[2:].split('.'):
        data = data[key]
    return data


def read_settings():
    con = ro(DB)
    data = json.loads(con.execute('SELECT data FROM settings_store WHERE id = 1').fetchone()[0])
    con.close()
    return data


def patch_settings(values, remove=()):
    """Sets each `$.a.b` path to its value and deletes the paths in `remove`."""
    assert hindsight_procs()[1] is None, 'Backglance must not be running'
    con = sqlite3.connect(DB)
    for path, v in values.items():
        con.execute('UPDATE settings_store SET data = json_set(data, ?, json(?)) WHERE id = 1',
                    (path, json.dumps(v)))
    for path in remove:
        con.execute('UPDATE settings_store SET data = json_remove(data, ?) WHERE id = 1', (path,))
    con.commit()
    con.close()


def read_plugins():
    """{plugin id: enabled}, and Focus's two values this script changes (None if never saved)."""
    con = ro(DB)
    enabled = {i: bool(e) for i, e in con.execute('SELECT id, enabled FROM plugins')}
    con.close()
    focus = {'minimizeToIsland': None, 'quit': None}
    if os.path.exists(FOCUS_DB):
        con = ro(FOCUS_DB)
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


def write_focus(island, quit):
    """Sets Focus's "minimize to island" setting and whether the user quit Focus, in the
    database Focus keeps for itself. Focus shows its island only when the first is on and the
    second is off."""
    con = sqlite3.connect(FOCUS_DB)
    # The same table Focus makes when it starts
    con.execute('CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, version INTEGER NOT NULL)')
    con.execute("INSERT OR IGNORE INTO kv VALUES ('settings', '{}', 0)")
    con.execute("UPDATE kv SET value = json_set(value, '$.minimizeToIsland', json(?)) WHERE key = 'settings'",
                (json.dumps(island),))
    con.execute("INSERT INTO kv VALUES ('quit', ?, 0) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                (json.dumps(quit),))
    con.commit()
    con.close()


def apply_setting(switches, plugins):
    shots, ocr = SWITCHES[switches]
    patch_settings({'$.screenshotEnabled': shots, '$.memoryOcrResident': ocr})
    con = sqlite3.connect(DB)
    # Focus alone, or no plugin at all
    con.execute('UPDATE plugins SET enabled = CASE WHEN id = ? THEN 1 ELSE 0 END',
                (FOCUS if plugins != 'none' else None,))
    con.commit()
    con.close()
    if plugins != 'none':
        write_focus(island=plugins == 'focus_island', quit=False)


def save_original(was_running):
    data = read_settings()
    settings, absent = {}, []
    for path in SAVED:
        try:
            settings[path] = json_path(data, path)
        except KeyError:
            absent.append(path)
    enabled, focus = read_plugins()
    with open(ORIGINAL, 'w') as f:
        json.dump({'settings': settings, 'absent': absent, 'plugins': enabled, 'focus': focus,
                   'was_running': was_running}, f, indent=1)


def put_back():
    """Writes back what save_original saved; returns whether the app was running."""
    with open(ORIGINAL) as f:
        o = json.load(f)
    patch_settings(o['settings'], o['absent'])
    con = sqlite3.connect(DB)
    con.executemany('UPDATE plugins SET enabled = ? WHERE id = ?', [(int(e), i) for i, e in o['plugins'].items()])
    con.commit()
    con.close()
    if FOCUS in o['plugins']:
        write_focus(bool(o['focus']['minimizeToIsland']), bool(o['focus']['quit']))
    os.replace(ORIGINAL, ORIGINAL.replace('.json', '.restored.json'))
    return o['was_running']


# ── app control ──

def main_window(pid):
    return next((h for h, p, _, t in top_windows() if p == pid and t in MAIN_TITLES), None)


QUIT_WORDS = ('退出', '結束', 'Quit', 'Exit', '終了', 'Salir', 'Sair')


def quit_app():
    """Right-click the tray icon and press its quit item, as a user would."""
    if hindsight_procs()[1] is None:
        return
    with UI:
        _quit_from_tray()
    for _ in range(60):
        time.sleep(0.5)
        if hindsight_procs()[1] is None:
            return
    raise RuntimeError('Backglance did not quit')


def _quit_from_tray():
    bar = auto.PaneControl(ClassName='Shell_TrayWnd', searchDepth=1)
    overflow = auto.PaneControl(searchDepth=1, ClassName='TopLevelWindowForOverflowXamlIsland')
    for _ in range(3):
        # On the taskbar, or among the hidden icons if their flyout is open.
        icon = next((i for root in (bar, overflow) if root.Exists(0.5)
                     for i in [root.ButtonControl(searchDepth=8, RegexName='^(Backglance|Hindsight)')]
                     if i.Exists(0.5)), None)
        if icon:
            break
        # The first tray button opens (or closes) the hidden-icons flyout.
        bar.ButtonControl(searchDepth=8, ClassName='SystemTray.NormalButton').GetInvokePattern().Invoke()
        time.sleep(1)
    else:
        raise RuntimeError('tray icon not found')
    icon.RightClick(simulateMove=False)
    menu = auto.MenuControl(searchDepth=1, ClassName='#32768')
    items = menu.GetChildren() if menu.Exists(3) else []
    item = next((i for i in items if any(w in i.Name for w in QUIT_WORDS)), None)
    if item is None:
        auto.SendKeys('{Esc}')
        raise RuntimeError('quit item not found')
    log('quit:', item.Name)
    item.GetInvokePattern().Invoke()


def launch_app():
    # Through Explorer, so the app is not a child of this script (or of its terminal).
    with UI:
        subprocess.Popen(['explorer.exe', APP])
        for _ in range(120):
            time.sleep(0.5)
            _, main = hindsight_procs()
            if main and main_window(main):
                return main
    raise RuntimeError('Backglance window did not appear')


def arrange(main):
    """Moves the main window to the right edge of the screen; returns the rectangle left of it
    for the fake user's windows."""
    h = main_window(main)
    r = wintypes.RECT()
    user32.GetWindowRect(h, ctypes.byref(r))
    sw, sh = user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)
    width = r.right - r.left
    with UI:
        user32.SetWindowPos(h, 0, sw - width, 0, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
    room = sw - width
    if room < 640:
        log(f'warning: only {room} px left of the main window, so the other windows cover part of it')
    return (0, 0, max(640, min(1280, room)), min(900, sh - 60))


def close_window(main):
    with UI:
        user32.PostMessageW(main_window(main), WM_CLOSE, 0, 0)
        time.sleep(1)
    if main_window(main):
        raise RuntimeError('window still open')
    log('closed window')


def restore():
    """Puts back the settings saved in original_settings.json and reopens the app if it was
    running."""
    if not os.path.exists(ORIGINAL):
        sys.exit(f'{ORIGINAL} does not exist: nothing to put back')
    quit_app()
    if put_back():
        close_window(launch_app())       # it was running with its window closed
    log('restored')


# ── sampling ──

class Run:
    def __init__(self, act):
        self.act = act
        self.phases = []
        self.gpu = Gpu()
        fields = ['t', 'phase', 'pid', 'role', 'cpu_s', 'footprint', 'resident', 'commit', 'disk_r', 'disk_w',
                  'energy_nj', 'wakeups', 'start', 'gpu_ns', 'gpu_pct']
        self.file = open(os.path.join(OUT, 'samples.csv'), 'w', newline='')
        self.writer = csv.DictWriter(self.file, fieldnames=fields)
        self.writer.writeheader()

    def sample(self, state, secs, switches='', plugins='', rnd=0, backlog=False):
        """Samples for `secs`. With `backlog`, goes on until at most BACKLOG_OK screenshots
        wait for OCR, or WARMUP_MAX has passed."""
        phase = '_'.join(x for x in (state, switches, plugins, rnd and f'r{rnd}') if x)
        log(f'phase {phase} ({secs:.0f} s)')
        start, c0 = time.time(), counts()
        n = unplugged = 0
        while True:
            now = time.time()
            if now - start >= secs and (not backlog or now - start >= WARMUP_MAX
                                        or n % SLOW == 0 and pending() <= BACKLOG_OK):
                break
            procs, _ = hindsight_procs()
            slow = n % SLOW == 0
            g = self.gpu.per_pid() if slow else {}
            for p, role in procs:
                try:
                    with p.oneshot():
                        cpu, mem, io = p.cpu_times(), p.memory_full_info(), p.io_counters()
                except psutil.Error:
                    continue
                self.writer.writerow({'t': f'{now:.3f}', 'phase': phase, 'pid': p.pid, 'role': role,
                                      'cpu_s': cpu.user + cpu.system, 'footprint': mem.uss, 'resident': mem.wset,
                                      'commit': mem.private, 'disk_r': io.read_bytes, 'disk_w': io.write_bytes,
                                      'start': p.create_time(), 'gpu_pct': g.get(p.pid, 0) if slow else ''})
            if slow:
                self.writer.writerow({'t': f'{now:.3f}', 'phase': phase, 'pid': 0, 'role': 'sys_dwm',
                                      'cpu_s': dwm_cpu()})
                unplugged += on_battery()
            n += 1
            time.sleep(max(0, start + n * TICK - time.time()))
        c1 = counts()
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
        apply_setting(switches, plugins)
        main_pid = launch_app()
        self.act.rect = arrange(main_pid)
        log(switches, plugins, f'round {rnd}', 'launched', main_pid)
        at = dict(switches=switches, plugins=plugins, rnd=rnd)
        self.sample('warmup', WARMUP, backlog=SWITCHES[switches][1], **at)
        self.sample('open', MEASURE, **at)
        if (switches, plugins) == ('off', 'none'):
            # The fake user's windows are maximized from their next switch on
            self.act.cover = True
            self.sample('cover_settle', SETTLE, **at)
            self.sample('covered', MEASURE, **at)
            self.act.cover = False
        close_window(main_pid)
        self.sample('settle', SETTLE, **at)
        self.sample('closed', MEASURE, **at)
        quit_app()


def main():
    if sys.argv[1:] == ['restore']:
        return restore()
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(2)   # window sizes in real pixels
    except OSError:
        pass
    os.makedirs(OUT, exist_ok=True)
    if os.path.exists(ORIGINAL):
        sys.exit(f'{ORIGINAL} exists, so an earlier run did not put the settings back. '
                 'Run "python bench_win.py restore" first.')
    if FOCUS not in read_plugins()[0] and any(p != 'none' for _, p in PLAN):
        sys.exit('Focus is not installed. Install it, or leave out its settings with BENCH_ONLY.')
    waiting = pending()
    if waiting > BACKLOG_LIMIT and any(SWITCHES[s][1] for s, _ in PLAN):
        sys.exit(f'{waiting} screenshots wait for OCR. Recognize them in the app first, then start again.')
    prepare_docs()
    save_original(was_running=hindsight_procs()[1] is not None)
    log('settings', [f'{s}/{p}' for s, p in PLAN], 'rounds', ROUNDS, 'scale', S)

    ctypes.windll.kernel32.SetThreadExecutionState(0x80000003)   # no sleep, display on
    act = Activity()
    act.start()
    run = Run(act)
    try:
        quit_app()
        patch_settings(FIXED)
        run.sample('baseline', BASELINE)
        for rnd in range(1, ROUNDS + 1):
            for switches, plugins in (PLAN if rnd % 2 else PLAN[::-1]):
                run.setting(switches, plugins, rnd)
    finally:
        run.file.close()
        act.stop.set()
        act.join(timeout=60)
        act.cleanup()
        try:
            restore()
        finally:
            ctypes.windll.kernel32.SetThreadExecutionState(0x80000000)


if __name__ == '__main__':
    main()
