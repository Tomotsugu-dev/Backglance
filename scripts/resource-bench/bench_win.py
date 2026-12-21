#!/usr/bin/env python3
"""Resource benchmark for the installed Backglance (Windows only). common.py says what it
measures and how.

The script quits the app through its tray menu. The fake user switches between Notepad, an
Explorer folder and Calculator. Do not use the computer during the run; two rounds of the five
settings take about 1.75 hours.

    uv run --with psutil --with pywin32 --with uiautomation python bench_win.py

Memory (footprint) is the private working set, Task Manager's "Memory" column;
commit holds private bytes. Windows has no per-process energy counter, so
energy_nj stays empty. GPU is the summed utilization of the process's GPU engines.
"""
import ctypes, os, random, re, subprocess, threading, time
from collections import defaultdict
from ctypes import wintypes

import psutil
import uiautomation as auto
import win32pdh

from common import DOCS, MAIN_TITLES, WORDS, Bench, log

# An install from before the rename keeps its old folder when it updates
APP = next((p for p in (os.path.expandvars(rf'%LOCALAPPDATA%\{folder}\hindsight.exe')
                        for folder in ('Backglance', 'hindsight'))
            if os.path.exists(p)),
           os.path.expandvars(r'%LOCALAPPDATA%\Backglance\hindsight.exe'))
DATA = os.path.expandvars(r'%APPDATA%\Hindsight')

user32 = ctypes.WinDLL('user32', use_last_error=True)
WM_CLOSE, WM_CHAR = 0x0010, 0x0102
SW_MAXIMIZE, SW_RESTORE = 3, 9
SWP_NOSIZE, SWP_NOZORDER, SWP_NOACTIVATE = 0x0001, 0x0004, 0x0010
ENUM_PROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
# Held by the fake user for each keystroke, mouse move and app switch, and by the
# tray, launch and close steps, so a switch cannot dismiss the tray menu.
UI = threading.Lock()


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


def main_window(pid):
    return next((h for h, p, _, t in top_windows() if p == pid and t in MAIN_TITLES), None)


# ── fake user activity ──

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


QUIT_WORDS = ('退出', '結束', 'Quit', 'Exit', '終了', 'Salir', 'Sair')


def _quit_from_tray():
    bar = auto.PaneControl(ClassName='Shell_TrayWnd', searchDepth=1)
    overflow = auto.PaneControl(searchDepth=1, ClassName='TopLevelWindowForOverflowXamlIsland')
    for _ in range(3):
        # On the taskbar, or among the hidden icons if their flyout is open. The class leaves out
        # the app's own taskbar button, which has the same name while the main window is open.
        icon = next((i for root in (bar, overflow) if root.Exists(0.5)
                     for i in [root.ButtonControl(searchDepth=8, ClassName='SystemTray.NormalButton',
                                                  RegexName='^(Backglance|Hindsight)')]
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


class WinBench(Bench):
    EXTRA_FIELDS = ('commit',)
    OCR_RUNTIME = 'onnxruntime.dll'

    def __init__(self):
        super().__init__(DATA)
        self.roles = {}
        self.gpu = Gpu()

    def processes(self):
        mains = [p for p in psutil.process_iter(['name', 'cmdline'])
                 if p.info['name'] == 'hindsight.exe' and '--ocr-worker' not in (p.info['cmdline'] or [])]
        if not mains:
            return [], None
        main = mains[0]
        out = []
        for p in [main] + main.children(recursive=True):
            try:
                key = (p.pid, p.create_time())
                if key not in self.roles:
                    self.roles[key] = role_of(p, main.pid)
                out.append((p, self.roles[key]))
            except psutil.Error:
                pass
        return out, main.pid

    def measure(self, p):
        try:
            with p.oneshot():
                cpu, mem, io = p.cpu_times(), p.memory_full_info(), p.io_counters()
        except psutil.Error:
            return None
        return {'cpu_s': cpu.user + cpu.system, 'footprint': mem.uss, 'resident': mem.wset,
                'commit': mem.private, 'disk_r': io.read_bytes, 'disk_w': io.write_bytes,
                'start': p.create_time()}

    def gpu_per_pid(self, pids):
        return self.gpu.per_pid()

    def system_cpu(self):
        dwm = sum(sum(p.cpu_times()[:2]) for p in psutil.process_iter(['name']) if p.info['name'] == 'dwm.exe')
        return [('sys_dwm', dwm)]

    def launch(self):
        # Through Explorer, so the app is not a child of this script (or of its terminal).
        with UI:
            subprocess.Popen(['explorer.exe', APP])
            for _ in range(120):
                time.sleep(0.5)
                _, main = self.processes()
                if main and main_window(main):
                    return main
        raise RuntimeError('Backglance window did not appear')

    def arrange(self, main):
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

    def close_window(self, main):
        with UI:
            user32.PostMessageW(main_window(main), WM_CLOSE, 0, 0)
            time.sleep(1)
        if main_window(main):
            raise RuntimeError('window still open')
        log('closed window')

    def quit(self):
        """Right-clicks the tray icon and presses its quit item, as a user would."""
        if not self.running():
            return
        with UI:
            _quit_from_tray()
        for _ in range(60):
            time.sleep(0.5)
            if not self.running():
                return
        raise RuntimeError('Backglance did not quit')

    def start_activity(self):
        act = Activity()
        act.start()
        return act

    def main(self):
        try:
            ctypes.windll.shcore.SetProcessDpiAwareness(2)   # window sizes in real pixels
        except OSError:
            pass
        ctypes.windll.kernel32.SetThreadExecutionState(0x80000003)   # no sleep, display on
        try:
            super().main()
        finally:
            ctypes.windll.kernel32.SetThreadExecutionState(0x80000000)


if __name__ == '__main__':
    WinBench().main()
