# Resource Usage

Backglance’s memory and CPU usage mainly depend on four things: whether screenshots are enabled, whether background OCR is enabled, whether the main window is being displayed, and which plugins are enabled.

These are the results for Backglance 0.14.1. For earlier versions, see the [resource usage of past versions](./resource-usage-history.md).

- [Windows results](#windows-results)
- [macOS results](#macos-results)
- [Test conditions](#test-conditions)
- [Detailed data](#detailed-data)
  - [Windows data](#windows-data)
    - [Each configuration](#each-configuration)
    - [Per process](#per-process)
    - [Short peaks](#short-peaks)
  - [macOS data](#macos-data)
    - [Each configuration](#each-configuration-1)
    - [Per process](#per-process-1)
    - [Short peaks](#short-peaks-1)

## Windows results

| Settings | Main window open | Main window closed |
| --- | --- | --- |
| Screenshots and background OCR off (default) | About 135 MB memory, 1.0% CPU | About 27 MB memory, 0.6% CPU |
| Screenshots only | About 135 MB memory, 1.3% CPU | About 28 MB memory, 0.4% CPU |
| Screenshots and background OCR | About 380 MB memory, 3.2% CPU | About 280 MB memory, 2.2% CPU |
| Focus plugin | About 180 MB memory, 1.6% CPU | About 145 MB memory, 0.6% CPU |
| Focus plugin and island | About 205 MB memory, 2.0% CPU | About 175 MB memory, 0.7% CPU |

> 1. Memory figures use the same metric as Task Manager’s “Memory” column: the private working set.
> 2. CPU usage is the average; 100% means one core is fully utilized.
> 3. Power was not measured because Windows does not provide per-process power consumption data.
> 4. GPU usage is negligible, less than 0.3% in total.
> 5. When the main window is closed, the Windows version keeps its web processes in a suspended state. Their memory usage drops from around 116 MB to around 8 MB within about 30 seconds. With the Focus plugin on, it does not drop; see [Per process](#per-process).
> 6. The Focus plugin was measured with screenshots and background OCR off.

## macOS results

| Settings | Main window open | Main window closed |
| --- | --- | --- |
| Screenshots and background OCR off (default) | About 195 MB memory, 3.0% CPU, 4 mW power | About 45 MB memory, 0.2% CPU, under 1 mW power |
| Screenshots only | About 180 MB memory, 3.0% CPU, 8 mW power | About 50 MB memory, 0.3% CPU, 5 mW power |
| Screenshots and background OCR | About 305 MB memory, 4.6% CPU, 54 mW power | About 145 MB memory, 1.6% CPU, 43 mW power |
| Focus plugin | About 220 MB memory, 3.7% CPU, 5 mW power | About 90 MB memory, 1.0% CPU, 2 mW power |
| Focus plugin and island | About 255 MB memory, 4.4% CPU, 7 mW power | About 135 MB memory, 1.3% CPU, 2 mW power |

> 1. Memory figures use the same metric as the “Memory” column of Activity Monitor.
> 2. CPU usage is the average; 100% means one core is fully utilized.
> 3. Power is the average per-process estimate reported by macOS. It is useful for comparing configurations, but does not equal actual power consumption.
> 4. GPU usage is negligible, less than 0.2% in total.
> 5. When the main window is closed, the macOS version ends the main window’s web process. Memory drops about 60–90 seconds later. With the Focus plugin on, the plugin’s web processes keep running; see [Per process](#per-process-1).
> 6. The Focus plugin was measured with screenshots and background OCR off.

## Test conditions

- Windows: desktop PC with an AMD Ryzen 9 9950X3D, 64 GB memory, Windows 11 Pro, Backglance 0.14.1 and the Focus plugin 0.2.5. During the test, text was typed automatically in Notepad, with the active app switching between Notepad, File Explorer, and Calculator.
- macOS: MacBook Air with Apple M5, 24 GB memory, macOS 27, plugged in, running Backglance 0.14.1 and the Focus plugin 0.2.5. During the test, text was typed automatically in TextEdit, with the active app switching between TextEdit, Finder, and Calculator.
- Screenshots were taken every 30 seconds, and also when the active app changed. The active app was switched every 10–25 seconds.
- Each configuration ran for 90 seconds first. Then it was measured for 3 minutes with the main window open. After the main window was closed, it was measured for 3 more minutes, starting 45 seconds later.
- Backglance was restarted before each configuration. Memory usage may be higher after a long continuous run.

These figures reflect the devices and usage patterns tested here; results will vary on other computers. Each configuration was measured once, so treat CPU differences of a few tenths of a percent, and memory differences of 10–15 MB with the main window open, as noise. The test scripts and the full records: [Windows](https://github.com/Tomotsugu-dev/Backglance/blob/main/scripts/resource-bench/results/2026-12-20-windows-0.14.1.md), [macOS](https://github.com/Tomotsugu-dev/Backglance/blob/main/scripts/resource-bench/results/2026-12-21-macos-0.14.1.md).

## Detailed data

### Windows data

#### Each configuration

| Settings | Main window | Memory average / peak | CPU average / peak | GPU | Screenshots | OCR |
| --- | --- | --- | --- | --- | --- | --- |
| Screenshots and background OCR off (default) | 🟠 Closed | 27 / 29 MB | 0.6% / 21% | 0 | 0 | 0 |
| Screenshots only | 🟠 Closed | 28 / 30 MB | 0.4% / 3% | 0 | 9 | 0 |
| Screenshots and background OCR | 🟠 Closed | 278 / 311 MB | 2.2% / 40% | 0.27% | 10 | 10 |
| Focus plugin | 🟠 Closed | 146 / 149 MB | 0.6% / 6% | 0 | 0 | 0 |
| Focus plugin and island | 🟠 Closed | 175 / 179 MB | 0.7% / 6% | 0 | 0 | 0 |
| Screenshots and background OCR off (default) | 🟢 Open | 134 / 142 MB | 1.0% / 7% | 0.02% | 0 | 0 |
| Screenshots only | 🟢 Open | 134 / 138 MB | 1.3% / 9% | 0.01% | 10 | 0 |
| Screenshots and background OCR | 🟢 Open | 382 / 407 MB | 3.2% / 56% | 0.29% | 10 | 10 |
| Focus plugin | 🟢 Open | 179 / 188 MB | 1.6% / 14% | 0.01% | 0 | 0 |
| Focus plugin and island | 🟢 Open | 207 / 215 MB | 2.0% / 10% | 0.02% | 0 | 0 |

> 1. Peaks are the highest readings from samples taken every 2 seconds.
> 2. The last two columns count screenshots captured and screenshots processed by OCR during the 3-minute measurement period.

#### Per process

Average memory of each process with the main window closed:

| Process | Screenshots and background OCR off (default) | Focus plugin | Focus plugin and island |
| --- | --- | --- | --- |
| Backglance main process | 19 MB | 19 MB | 22 MB |
| Web renderer processes | 0.5 MB (1 process) | 50 MB (3 processes) | 72 MB (4 processes) |
| Web GPU process | 2.4 MB | 35 MB | 37 MB |
| Web browser process | 2.4 MB | 30 MB | 32 MB |
| Web network, storage and other processes | 3.1 MB | 12 MB | 12 MB |

> 1. The web processes belong to the system’s WebView2 runtime, which displays the main window and the plugins’ pages. With the main window open, they use about 116 MB in total.
> 2. Without plugins, the web processes drop to around 8 MB in total about 30 seconds after the main window closes. With the Focus plugin on, they stay at about 127 MB.
> 3. Turning on background OCR adds about 250 MB.

#### Short peaks

| Activity | CPU peak |
| --- | --- |
| Capturing one screenshot | About 3% in total |
| Recognizing text in one screenshot | About 40%–56% in total |

> 1. Peaks are averages over 2 seconds. Instantaneous peaks can be higher and last for less time.
> 2. This time, Windows peaks were recorded only as the total of all processes.

### macOS data

#### Each configuration

| Settings | Main window | Memory average / peak | CPU average / peak | GPU | Power | Screenshots | OCR |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Screenshots and background OCR off (default) | 🟠 Closed | 46 / 59 MB | 0.2% / 3% | 0 | 0.8 mW | 0 | 0 |
| Screenshots only | 🟠 Closed | 50 / 64 MB | 0.3% / 2% | 0 | 4.5 mW | 10 | 0 |
| Screenshots and background OCR | 🟠 Closed | 146 / 183 MB | 1.6% / 53% | 0 | 43 mW | 10 | 10 |
| Focus plugin | 🟠 Closed | 88 / 103 MB | 1.0% / 7% | 0 | 1.7 mW | 0 | 0 |
| Focus plugin and island | 🟠 Closed | 137 / 142 MB | 1.3% / 7% | 0 | 2.3 mW | 0 | 0 |
| Screenshots and background OCR off (default) | 🟢 Open | 194 / 295 MB | 3.0% / 7% | 0.06% | 3.8 mW | 0 | 0 |
| Screenshots only | 🟢 Open | 180 / 284 MB | 3.0% / 8% | 0.07% | 8.2 mW | 10 | 0 |
| Screenshots and background OCR | 🟢 Open | 305 / 350 MB | 4.6% / 56% | 0.11% | 54 mW | 10 | 9 |
| Focus plugin | 🟢 Open | 218 / 309 MB | 3.7% / 12% | 0.05% | 4.8 mW | 0 | 0 |
| Focus plugin and island | 🟢 Open | 255 / 366 MB | 4.4% / 12% | 0.04% | 6.5 mW | 0 | 0 |

> 1. Peaks are the highest readings from samples taken every 2 seconds.
> 2. The last two columns count screenshots captured and screenshots processed by OCR during the 3-minute measurement period.

#### Per process

Average memory of each process with the main window closed:

| Process | Screenshots and background OCR off (default) | Focus plugin | Focus plugin and island |
| --- | --- | --- | --- |
| Backglance main process | 40 MB | 43 MB | 44 MB |
| Web content processes | 0 (no process) | 26 MB (1 process) | 73 MB (2 processes) |
| Graphics process | 1.1 MB | 15 MB | 15 MB |
| Network process | 4.2 MB | 4.5 MB | 4.6 MB |

> 1. The last three are WebKit system processes, which display the main window and the plugins’ pages. With the main window open, its web content process uses about 110–127 MB and the graphics process about 20 MB.
> 2. The Focus plugin adds one web content process, and the island adds one more. During about 7 minutes of measurement, the island’s process grew from 31 MB to 56 MB. In another copy of Backglance that had run for 19 hours, these two processes used 40 MB and 67 MB, so the growth stops at some point. This test did not find where.
> 3. With background OCR on, the text recognition process uses about 94 MB with the main window closed and about 111 MB with it open.

#### Short peaks

| Activity | CPU peak |
| --- | --- |
| Capturing one screenshot | About 2%–3% in the main process |
| Recognizing text in one screenshot | About 53% in the text recognition process |
| On first enabling background OCR, recognizing 33 queued screenshots | 161%, finished in about 6 seconds |

> Peaks are averages over 2 seconds. Instantaneous peaks can be higher and last for less time.
