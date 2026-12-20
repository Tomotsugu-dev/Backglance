#!/usr/bin/env python3
"""Resource benchmark for the installed Backglance (Linux, X11 sessions only). common.py says
what it measures and how.

It needs an X11 session (on Ubuntu, choose "Ubuntu on Xorg" at login) and the tools wmctrl and
xdotool: the fake user and the window steps use them, and Wayland has no common way to fake
input. Linux has no island, so the plugin levels are none and Focus.

The script cannot press the tray menu, so it ends the app with SIGTERM. The app then skips its
exit steps and loses at most the last 30 s of the fake user's activity.

The fake user uses the first text editor, file manager and calculator it finds (Text Editor,
Files and Calculator on Ubuntu). Do not use the computer during the run; two rounds of the
seven settings take about 3.5 hours.

    sudo apt install wmctrl xdotool
    uv run --with psutil python bench_linux.py

Memory (footprint) is USS, the memory only this process uses; pss adds its share of the memory
it shares. Linux has no per-process energy counter, so energy_nj stays empty. GPU is the busy
time of the process's GPU engines that the kernel reports in DRM fdinfo; drivers that do not
report it, such as NVIDIA's own driver, leave it empty. sys_compositor is the CPU of the window
manager and the X server.
"""
import os, random, shutil, signal, subprocess, sys, threading, time

import psutil

from common import DOCS, MAIN_TITLES, WORDS, Bench, log

APP = shutil.which('hindsight') or '/usr/bin/hindsight'
DATA = os.path.join(os.environ.get('XDG_DATA_HOME') or os.path.expanduser('~/.local/share'), 'Hindsight')
EDITORS = ('gnome-text-editor', 'gedit', 'xed', 'pluma', 'mousepad', 'kate')
FILE_MANAGERS = ('nautilus', 'nemo', 'caja', 'thunar', 'dolphin', 'pcmanfm')
CALCULATORS = ('gnome-calculator', 'mate-calc', 'galculator', 'kcalc')
COMPOSITORS = {'gnome-shell', 'Xorg', 'Xwayland', 'mutter', 'kwin_x11', 'kwin_wayland', 'xfwm4', 'marco',
               'muffin', 'cinnamon', 'picom', 'compiz'}
# Held by the fake user for each word, mouse move and app switch, and by the launch and close
# steps, so they do not run into each other.
UI = threading.Lock()


def sh(*args):
    return subprocess.run(args, capture_output=True, text=True).stdout


def first(names):
    return next((n for n in names if shutil.which(n)), None)


def program(pid):
    """The program name of a process, or '' if it is gone."""
    try:
        p = psutil.Process(pid)
        cmd = p.cmdline()
        return os.path.basename(cmd[0]) if cmd else p.name()
    except psutil.Error:
        return ''


def start(cmd):
    subprocess.Popen(cmd, start_new_session=True, stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


# ── windows ──

def windows():
    """[(window id, pid, title)] of the windows the window manager lists."""
    out = []
    for line in sh('wmctrl', '-lp').splitlines():
        parts = line.split(None, 4)
        if len(parts) >= 4 and parts[2].isdigit():
            out.append((parts[0], int(parts[2]), parts[4] if len(parts) == 5 else ''))
    return out


def main_window(pid):
    return next((w for w, p, t in windows() if p == pid and t in MAIN_TITLES), None)


def screen_size():
    w, h = sh('xdotool', 'getdisplaygeometry').split()
    return int(w), int(h)


# ── fake user activity ──

class Activity(threading.Thread):
    """Editor (type) → file manager folder → calculator → editor (type), until stopped.
    It types only while the active window is the editor showing one of our files, so the
    keys cannot land in another app. The mouse only moves.
    Each window it brings to the front goes to `rect` (x, y, width, height), or is
    maximized while `cover` is set."""

    def __init__(self, editor, files, calc):
        super().__init__(daemon=True)
        self.editor, self.files, self.calc = editor, files, calc
        self.stop = threading.Event()
        self.w = self.on_line = 0
        self.rect, self.cover = None, False
        random.seed(42)
        self.center = tuple(v // 2 for v in screen_size())
        self.before = {program(p.pid) for p in psutil.process_iter()}

    def is_editor(self, pid, title):
        return program(pid) == self.editor and 'hs-bench-' in title and 'hs-bench-files' not in title

    def idle(self, secs):
        """Waits, moving the mouse twice a second (keeps the idle timer at zero)."""
        end = time.time() + secs
        while time.time() < end and not self.stop.is_set():
            pos = dict(line.split('=') for line in sh('xdotool', 'getmouselocation', '--shell').split())
            dx = random.randint(-40, 40) + (self.center[0] - int(pos.get('X', 0))) // 20
            dy = random.randint(-30, 30) + (self.center[1] - int(pos.get('Y', 0))) // 20
            with UI:
                sh('xdotool', 'mousemove_relative', '--', str(dx), str(dy))
            time.sleep(0.5)

    def place(self, w):
        with UI:
            if self.cover:
                sh('wmctrl', '-i', '-r', w, '-b', 'add,maximized_vert,maximized_horz')
            elif self.rect:
                sh('wmctrl', '-i', '-r', w, '-b', 'remove,maximized_vert,maximized_horz')
                sh('wmctrl', '-i', '-r', w, '-e', '0,{},{},{},{}'.format(*self.rect))

    def show(self, match, cmd):
        find = lambda: next((w for w, p, t in windows() if match(p, t)), None)
        w = find()
        if w is None:
            start(cmd)
            for _ in range(20):
                time.sleep(0.5)
                w = find()
                if w:
                    break
        if w:
            with UI:
                sh('wmctrl', '-i', '-a', w)
            self.place(w)

    def edit(self, name):
        path = os.path.join(DOCS, name)
        self.show(self.is_editor, [self.editor, path])
        # Opening the file again switches the editor to its tab.
        start([self.editor, path])
        self.idle(1.5)

    def typing_target(self):
        """Whether the active window is the editor showing one of our files."""
        out = sh('xdotool', 'getactivewindow', 'getwindowpid', 'getwindowname').splitlines()
        return len(out) >= 2 and out[0].isdigit() and self.is_editor(int(out[0]), out[1])

    def type(self, secs):
        """Types words at about six characters a second, then saves."""
        end = time.time() + secs
        while time.time() < end and not self.stop.is_set():
            if not self.typing_target():
                self.idle(0.5)
                continue
            word = WORDS[self.w % len(WORDS)] + ' '
            self.w += 1
            with UI:
                sh('xdotool', 'type', '--delay', str(random.randint(120, 200)), word)
            self.on_line += 1
            if self.on_line == 12:
                with UI:
                    sh('xdotool', 'key', 'Return')
                self.on_line = 0
            if random.random() < 0.3:
                self.idle(0.5)
        if self.typing_target():
            with UI:
                sh('xdotool', 'key', 'ctrl+s')

    def run(self):
        folder = os.path.join(DOCS, 'hs-bench-files')
        while not self.stop.is_set():
            self.edit('hs-bench-a.txt')
            self.type(25)
            self.show(lambda p, t: program(p) == self.files and 'hs-bench-files' in t, [self.files, folder])
            self.idle(15)
            self.show(lambda p, t: program(p) == self.calc, [self.calc])
            self.idle(10)
            self.edit('hs-bench-b.txt')
            self.type(20)

    def cleanup(self):
        """Save both files, then close the windows we opened; leave apps that were
        already running."""
        for name in ('hs-bench-a.txt', 'hs-bench-b.txt'):
            start([self.editor, os.path.join(DOCS, name)])
            time.sleep(1.5)
            if self.typing_target():
                sh('xdotool', 'key', 'ctrl+s')
                time.sleep(1)
        for w, p, t in windows():
            name = program(p)
            if (name == self.files and 'hs-bench-files' in t
                    or name == self.calc and self.calc not in self.before
                    or name == self.editor and self.editor not in self.before):
                sh('wmctrl', '-i', '-c', w)


# ── measuring ──

def role_of(p, main):
    if p.pid == main:
        return 'main'
    cmd = p.cmdline()
    name = os.path.basename(cmd[0]) if cmd else p.name()
    if name == 'hindsight':
        return 'ocr_worker' if '--ocr-worker' in cmd else 'hindsight_child'
    if name.startswith('WebKit'):                # WebKitWebProcess, WebKitNetworkProcess, WebKitGPUProcess
        return 'webkit_' + name.removeprefix('WebKit').removesuffix('Process').lower()
    if name in ('bwrap', 'xdg-dbus-proxy'):      # the sandbox WebKit runs its processes in
        return 'webkit_sandbox'
    return name


def drm_ns(pid):
    """Busy time in ns of the GPU engines the process uses, summed, from the kernel's DRM
    fdinfo; None if the process has no GPU client the driver reports on."""
    try:
        fds = os.listdir(f'/proc/{pid}/fdinfo')
    except OSError:
        return None
    clients = {}
    for fd in fds:
        try:
            with open(f'/proc/{pid}/fdinfo/{fd}') as f:
                text = f.read()
        except OSError:
            continue
        if 'drm-engine-' not in text:
            continue
        client, ns = None, 0
        for line in text.splitlines():
            key, _, value = line.partition(':')
            if key == 'drm-client-id':
                client = value.strip()
            elif key.startswith('drm-engine-') and not key.startswith('drm-engine-capacity-'):
                ns += int(value.split()[0])
        # Several open files can belong to one client: count each client once
        clients[client] = ns
    return sum(clients.values()) if clients else None


class LinuxBench(Bench):
    PLUGIN_LEVELS = ('none', 'focus')
    EXTRA_FIELDS = ('pss',)
    OCR_RUNTIME = 'libonnxruntime.so'

    def __init__(self):
        super().__init__(DATA)
        self.roles = {}
        self.gpu_ok = None
        self.gpu_last = {}
        self.no_map = set()

    def check(self):
        if os.environ.get('XDG_SESSION_TYPE') != 'x11':
            sys.exit('This needs an X11 session. Log in with one (on Ubuntu, "Ubuntu on Xorg"), then start again.')
        missing = [t for t in ('wmctrl', 'xdotool', 'setsid') if not shutil.which(t)]
        missing += [kind for kind, names in (('a text editor', EDITORS), ('a file manager', FILE_MANAGERS),
                                             ('a calculator', CALCULATORS)) if not first(names)]
        if missing:
            sys.exit('Missing: ' + ', '.join(missing))
        if not os.path.exists(APP):
            sys.exit(f'{APP} does not exist. Install Backglance first.')

    def processes(self):
        app = os.path.realpath(APP)
        mains = [p for p in psutil.process_iter(['name', 'exe', 'cmdline'])
                 if p.info['exe'] == app and '--ocr-worker' not in (p.info['cmdline'] or [])]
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
                cpu, started = p.cpu_times(), p.create_time()
                try:
                    mem = p.memory_full_info()
                    uss, pss, rss = mem.uss, mem.pss, mem.rss
                except psutil.AccessDenied:
                    # A sandboxed process can hide its memory map; RSS also counts shared memory
                    rss = p.memory_info().rss
                    uss = pss = rss
                    if p.pid not in self.no_map:
                        self.no_map.add(p.pid)
                        log(f'warning: cannot read the private memory of pid {p.pid}; using its RSS')
                try:
                    io = p.io_counters()
                    disk_r, disk_w = io.read_bytes, io.write_bytes
                except psutil.AccessDenied:
                    disk_r = disk_w = ''
        except psutil.Error:
            return None
        return {'cpu_s': cpu.user + cpu.system, 'footprint': uss, 'resident': rss, 'pss': pss,
                'disk_r': disk_r, 'disk_w': disk_w, 'start': started}

    def gpu_per_pid(self, pids):
        if self.gpu_ok is None:
            # The compositor always draws with the GPU, so it shows whether the driver reports
            self.gpu_ok = any(drm_ns(p.pid) is not None for p in psutil.process_iter(['name'])
                              if p.info['name'] in COMPOSITORS)
            if not self.gpu_ok:
                log('this GPU driver does not report GPU time per process, so gpu_pct stays empty')
        if not self.gpu_ok:
            return None
        now, out = time.time(), {}
        for pid in pids:
            ns = drm_ns(pid) or 0
            if pid in self.gpu_last:
                t0, ns0 = self.gpu_last[pid]
                out[pid] = max(0, ns - ns0) / 1e9 / (now - t0) * 100
            self.gpu_last[pid] = (now, ns)
        return out

    def system_cpu(self):
        total = 0.0
        for p in psutil.process_iter(['name']):
            if p.info['name'] in COMPOSITORS:
                try:
                    total += sum(p.cpu_times()[:2])
                except psutil.Error:
                    pass
        return [('sys_compositor', total)]

    def launch(self):
        # Through setsid, so the app is not a child of this script (or of its terminal).
        with UI:
            subprocess.Popen(['setsid', '-f', APP], stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            for _ in range(120):
                time.sleep(0.5)
                _, main = self.processes()
                if main and main_window(main):
                    return main
        raise RuntimeError('Backglance window did not appear')

    def arrange(self, main):
        w = main_window(main)
        geo = dict(line.split('=') for line in sh('xdotool', 'getwindowgeometry', '--shell', str(int(w, 16))).split())
        screen_w, screen_h = screen_size()
        width = int(geo['WIDTH'])
        with UI:
            sh('wmctrl', '-i', '-r', w, '-e', f'0,{screen_w - width},0,-1,-1')
        room = screen_w - width
        if room < 640:
            log(f'warning: only {room} px left of the main window, so the other windows cover part of it')
        return (0, 0, max(640, min(1280, room)), min(900, screen_h - 60))

    def close_window(self, main):
        with UI:
            sh('wmctrl', '-i', '-c', main_window(main))
            time.sleep(1)
        if main_window(main):
            raise RuntimeError('window still open')
        log('closed window')

    def quit(self):
        _, main = self.processes()
        if main is None:
            return
        os.kill(main, signal.SIGTERM)
        for _ in range(60):
            time.sleep(0.5)
            if not self.running():
                return
        raise RuntimeError('Backglance did not quit')

    def start_activity(self):
        act = Activity(first(EDITORS), first(FILE_MANAGERS), first(CALCULATORS))
        act.start()
        return act


if __name__ == '__main__':
    LinuxBench().main()
