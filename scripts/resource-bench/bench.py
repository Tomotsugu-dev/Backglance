#!/usr/bin/env python3
"""Resource benchmark for the installed Backglance (macOS only). common.py says what it
measures and how.

The script quits the app through its tray menu. The fake user switches between TextEdit, a
Finder folder and Calculator. Do not use the computer during the run; two rounds of the five
settings take about 1.75 hours.

Build the two helpers in this folder first. The terminal needs Accessibility permission.

    swiftc -O -o axctl axctl.swift
    swiftc -O -o activity activity.swift
    uv run --with psutil python bench.py

Memory (footprint) is the physical footprint, the "Memory" column of Activity Monitor. GPU is
the GPU time of the process's Metal clients. macOS also counts energy and wakeups per process.
"""
import ctypes, os, plistlib, re, subprocess, sys, time

import psutil

from common import DOCS, HERE, Bench, log, on_battery

APP = '/Applications/Backglance.app'
EXE = APP + '/Contents/MacOS/hindsight'
DATA = os.path.expanduser('~/Library/Application Support/Hindsight')
AXCTL, ACTIVITY = os.path.join(HERE, 'axctl'), os.path.join(HERE, 'activity')

libproc = ctypes.CDLL('/usr/lib/libproc.dylib')
libc = ctypes.CDLL(None)
libc.responsibility_get_pid_responsible_for_pid.restype = ctypes.c_int
libc.responsibility_get_pid_responsible_for_pid.argtypes = [ctypes.c_int]
class _TB(ctypes.Structure):
    _fields_ = [('numer', ctypes.c_uint32), ('denom', ctypes.c_uint32)]
_tb = _TB(); libc.mach_timebase_info(ctypes.byref(_tb))
TICKS_TO_S = _tb.numer / _tb.denom / 1e9


def sh(*args, check=True):
    return subprocess.run(args, capture_output=True, text=True, check=check).stdout


def axctl(*args):
    return sh(AXCTL, *map(str, args), check=False).strip()


def main_window(pid):
    """(x, y, width, height) of the main window, or None if it is not open."""
    return tuple(map(int, axctl('main', pid).split())) or None


# ── fake user activity ──

class Activity:
    """The `activity` helper. It stops when its stdin closes, so it also stops if this script dies."""

    def __init__(self):
        self.p = subprocess.Popen([ACTIVITY, DOCS], stdin=subprocess.PIPE, text=True)
        # Bench calls stop.set(), as on the thread of the other platforms
        self.stop = self
        self._rect, self._cover = None, False

    def _send(self, *words):
        print(*words, file=self.p.stdin, flush=True)

    @property
    def rect(self):
        return self._rect

    @rect.setter
    def rect(self, r):
        self._rect = r
        self._send('rect', *r)

    @property
    def cover(self):
        return self._cover

    @cover.setter
    def cover(self, on):
        self._cover = on
        self._send('cover', int(on))

    def set(self):
        self.p.stdin.close()

    def join(self, timeout):
        try:
            self.p.wait(timeout)
        except subprocess.TimeoutExpired:      # the settings must still be put back
            self.p.kill()

    def cleanup(self):
        """The helper closes its own windows before it exits."""


# ── measuring ──

def rusage(pid):
    """proc_pid_rusage(RUSAGE_INFO_V6); None if the process is gone."""
    buf = (ctypes.c_uint64 * 80)()
    if libproc.proc_pid_rusage(pid, 6, ctypes.byref(buf)) != 0:
        return None
    f = lambda i: buf[2 + i]          # skip the 16-byte uuid
    return {'cpu_s': (f(0) + f(1)) * TICKS_TO_S, 'footprint': f(7), 'resident': f(6),
            'disk_r': f(16), 'disk_w': f(17), 'energy_nj': f(40),
            'wakeups': f(2) + f(3), 'start': f(8) * TICKS_TO_S}


def gpu_ns():
    """pid -> accumulated GPU time (ns) over all its Metal clients."""
    out = {}
    for c in plistlib.loads(subprocess.run(['ioreg', '-a', '-r', '-c', 'AGXDeviceUserClient'],
                                           capture_output=True).stdout or b'<plist><array/></plist>'):
        m = re.match(r'pid (\d+)', c.get('IOUserClientCreator', ''))
        if m:
            pid = int(m.group(1))
            out[pid] = out.get(pid, 0) + sum(u.get('accumulatedGPUTime', 0) for u in c.get('AppUsage', []))
    return out


class MacBench(Bench):
    def __init__(self):
        super().__init__(DATA)
        self.gpu_last = (time.time(), gpu_ns())

    def processes(self):
        procs = list(psutil.process_iter(['ppid', 'exe']))
        main = next((p.pid for p in procs if p.info['exe'] == EXE and p.info['ppid'] == 1), None)
        if main is None:
            return [], None
        out = []
        for p in procs:
            exe = p.info['exe'] or ''
            if p.pid == main:
                out.append((p, 'main'))
            elif p.info['ppid'] == main:
                out.append((p, 'ocr_worker' if exe == EXE else os.path.basename(exe) or 'child'))
            # launchd starts the WebKit processes, so they are not the app's children
            elif 'com.apple.WebKit.' in exe and libc.responsibility_get_pid_responsible_for_pid(p.pid) == main:
                out.append((p, 'webkit_' + exe.rsplit('com.apple.WebKit.', 1)[1]))
        return out, main

    def measure(self, p):
        return rusage(p.pid)

    def gpu_per_pid(self, pids):
        (t0, before), (t1, now) = self.gpu_last, (time.time(), gpu_ns())
        self.gpu_last = (t1, now)
        # A process that closes a Metal client loses that client's time
        return {p: max(0, now[p] - before.get(p, 0)) / 1e9 / (t1 - t0) * 100 for p in pids if p in now}

    def system_cpu(self):
        # ps also works for other users' processes
        total = dict.fromkeys(('WindowServer', 'replayd'), 0.0)
        for line in sh('ps', '-axo', 'time=,comm=').splitlines():
            t, comm = line.strip().split(None, 1)
            name = comm.rsplit('/', 1)[-1]
            if name in total:
                s = 0.0
                for x in t.replace('-', ':').split(':'):
                    s = s * 60 + float(x)
                total[name] += s
        return [('sys_' + name, s) for name, s in total.items()]

    def launch(self):
        sh('open', '-a', APP)
        for _ in range(120):
            time.sleep(0.5)
            _, main = self.processes()
            if main and main_window(main):
                return main
        raise RuntimeError('Backglance window did not appear')

    def arrange(self, main):
        left, top, screen_w, screen_h = map(int, axctl('screen').split())
        width = main_window(main)[2]
        log('main window:', axctl('move', main, left + screen_w - width, top))
        room = screen_w - width
        if room < 640:
            log(f'warning: only {room} points left of the main window, so the other windows cover part of it')
        return (left, top, max(640, min(1280, room)), min(900, screen_h))

    def close_window(self, main):
        log('close:', axctl('close', main))
        time.sleep(1)
        if main_window(main):
            raise RuntimeError('window still open')

    def quit(self):
        _, main = self.processes()
        if main is None:
            return
        log('quit:', axctl('quit', main))
        for _ in range(60):
            time.sleep(0.5)
            if not self.running():
                return
        raise RuntimeError('Backglance did not quit')

    def start_activity(self):
        return Activity()

    def check(self):
        if not (os.path.exists(AXCTL) and os.path.exists(ACTIVITY)):
            sys.exit('Build the two helpers first. The commands are at the top of this file.')
        if 'trusted=true' not in axctl('dump', os.getpid()):
            sys.exit('The terminal has no Accessibility permission. Allow it in System Settings.')
        if on_battery():
            sys.exit('The app pauses resident OCR on battery. Plug in the power, then start again.')

    def main(self):
        # No sleep and the display stays on until this script ends
        subprocess.Popen(['caffeinate', '-di', '-w', str(os.getpid())])
        super().main()


if __name__ == '__main__':
    MacBench().main()
