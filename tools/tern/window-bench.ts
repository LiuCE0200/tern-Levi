// Tern against Ghostty, kitty and iTerm2 as the apps you run: each in a window on this Mac's main
// display, on the same grid with the same font, timed by the CPU (user + system) and GPU time
// the processes that carry the stream spend, per role. Tern is its window and its session
// daemon, which both parse what the pane prints (`window`, `daemon`); Ghostty and kitty are one
// process each (`ghostty`, `kitty`; kitty's idle `kitten __atexit__` helper isn't counted);
// iTerm2 is its app, which reads the pane's pty itself, parses and draws (`iterm2`), and the
// iTermServer that started the pane's command and keeps its pty open for the app to survive a
// restart (`server`, next to nothing while output streams). Run it on an otherwise idle machine
// and leave the windows be.
//
//   just tern-window-bench stream [--corpus a,b] [--size MiB] [--runs N] [--warmup N]
//                                 [--apps LIST] [--scrollback N] [--window WxH] [--bin PATH]
//                                 [--ghostty APP] [--kitty APP] [--iterm APP] [--save NAME]
//   just tern-window-bench omp [--runs N] [--apps LIST] [--scrollback N] [--window WxH]
//                              [--bin PATH] [--ghostty APP] [--kitty APP] [--iterm APP]
//                              [--save NAME]
//
// --apps picks which of ghostty, kitty and iterm2 run against Tern (default all three); Tern
// always runs. The setup is Tern's baked profile (app/tern/src/profile.rs), opaque: Tern's
// window at --window points (default 1440x900, its default size) sets the grid, and every other
// app opens on that grid at the same place, all with SF Mono 13, 10 pt padding, ligatures on
// (except iTerm2's, see tools/tern/apps.ts), a blinking block cursor, --scrollback rows
// (default 200000, Tern's; Ghostty's byte limit lifted), and programs kept from the clipboard
// and from desktop notifications; otherwise each app's defaults. Tern (--bin, default
// target/release/tern) gets a private daemon and otherwise default settings; Ghostty
// (--ghostty, default /Applications/Ghostty.app) and kitty (--kitty, default
// /Applications/kitty.app) start from flags with none of the user's config, kitty's config
// directory a scratch one. iTerm2 (--iterm, default /Applications/iTerm.app) reads only its
// preferences domain, so the benchmark takes the domain over while it runs: it refuses to start
// while iTerm2 runs, sets the user's preferences aside in target/window-bench/iterm2-restore.json,
// writes its own (one profile, apps.ts) before each window, and afterwards puts the user's back
// and removes the iTerm2 state directories it made (a run that died is undone by the next). The
// apps other than Tern start through `open`, without the variables that name the terminal the
// harness runs in, as from the Dock. In each, window-bench.sh carries out the harness's
// commands from inside the terminal.
//
// stream: every corpus of tools/tern/corpora.ts (--corpus, default all; --size MiB, default 32)
// is `cat` into each app, --warmup times unmeasured, then --runs times (defaults 1 and 3), each
// app in a fresh window per corpus, the screen and scrollback cleared and the app idle before
// each run. `osc` is Ghostty's OSC corpus without what reaches past the window (notifications,
// clipboard, controls that cut a string short and ring the bell). A run lasts until the app's
// CPU goes quiet (150 ms under a quarter core) after `cat` returns, since Tern's window can
// still be drawing what its daemon has taken: MB/s comes from that. The CPU and GPU time run
// on until the app settles (two seconds in a row, each under a fifth of a core and alike), so
// work it defers counts (Ghostty compresses its scrollback once output has been quiet for
// 250 ms; the CPU column shows the deferred share in brackets), but not what it spends idling
// on the screen the stream left, which `idle after` shows in % of a core. Prints each app's
// medians per corpus and Tern's MB/s against each other app's.
//
// omp: one turn of omp (the `omp` on PATH) against tools/tern/omp-rig.ts's fake model over this
// repository: thinking, text and grep, read and bash calls, then a long Markdown answer, all
// cut from the spec text embedded as `SPEC`. omp's ANSI renderer runs in Ghostty (`ghostty`),
// kitty (`kitty`), iTerm2 (`iterm2`) and Tern (`tern-tui`, PI_TUI_NATIVE=0); the Tern Surface
// Protocol in Tern (`tern-tsp`). Each run opens a fresh window and starts omp with the prompt on
// its command line under script(1), which records every byte omp writes and reads, timed; the
// apps take turns, --runs times (default 3). `startup` runs from launching omp to its first
// model request, `turn` from there to 3 s after the last reply streamed. Prints the median CPU
// of the terminal and of omp (its own process; tools run in others), the terminal's GPU and the
// bytes each way.
//
// Every sample goes to target/window-bench/<scenario>.json (and <scenario>-NAME.json with
// --save NAME), keyed by app.
import { closeSync, constants, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync, writeSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { $ } from 'bun';
import { dlopen, FFIType, ptr } from 'bun:ffi';
import { ghosttyFlags, itermPrefs, kittyFlags, ternSettings } from './apps';
import { CORPORA, corpus, corpusPath, quote, ROOT, sha256 } from './corpora';
import { Model, ompHome, paneEnv, type Reply, trim } from './omp-rig';

const OUT = join(ROOT, 'target', 'window-bench');
const DRIVER = join(import.meta.dir, 'window-bench.sh');

/** CPU polling period while timing (ms). */
const POLL_MS = 10;
/** A stream is drawn once the app's CPU stays under DRAWN_SHARE of a core for DRAWN_MS. */
const DRAWN_MS = 150;
const DRAWN_SHARE = 0.25;
/**
 * An app has settled once two STEADY_MS stretches in a row each kept it under STEADY_CEILING of
 * a core, within STEADY_MARGIN of a core (or a quarter of the rate) of each other: work it
 * deferred is done, and what it spends now is idling (a cursor blink, an animation), however
 * much that is.
 */
const STEADY_MS = 1000;
const STEADY_CEILING = 0.2;
const STEADY_MARGIN = 0.02;
/** How long omp runs on after its last reply streamed. */
const TAIL_MS = 3000;

// ---------------------------------------------------------------------------------------------
// Options

const [scenario = '', ...args] = process.argv.slice(2);
/** Each scenario's options, all taking a value. */
const COMMON = ['--runs', '--apps', '--scrollback', '--window', '--bin', '--ghostty', '--kitty', '--iterm', '--save'];
const FLAGS: Record<string, string[]> = {
   stream: [...COMMON, '--corpus', '--size', '--warmup'],
   omp: COMMON,
};
const flags = FLAGS[scenario];
if (!flags) throw new Error('window-bench takes stream or omp (see the header)');
const options = new Map<string, string>();
for (let i = 0; i < args.length; i++) {
   const flag = args[i] ?? '';
   if (!flags.includes(flag)) throw new Error(`${scenario}: unknown option ${flag}`);
   const value = args[++i];
   if (!value || value.startsWith('--')) throw new Error(`${flag}: missing value`);
   if (options.has(flag)) throw new Error(`${flag}: specified more than once`);
   options.set(flag, value);
}
const option = (flag: string, fallback: string) => options.get(flag) ?? fallback;
function integer(flag: string, fallback: string, min: number) {
   const value = Number(option(flag, fallback));
   if (!Number.isSafeInteger(value) || value < min) throw new Error(`${flag}: expected an integer of at least ${min}`);
   return value;
}
const scrollback = integer('--scrollback', '200000', 0);
const [, width = '', height = ''] = /^(\d+)x(\d+)$/.exec(option('--window', '1440x900')) ?? [];
if (!width || !height) throw new Error('--window: expected WxH in points, e.g. 1440x900');
const bin = resolve(option('--bin', join(ROOT, 'target', 'release', 'tern')));
/** Each app Tern can run against: the option naming its bundle, and the default. */
const BUNDLE_FLAGS: Record<Other, [string, string]> = {
   ghostty: ['--ghostty', '/Applications/Ghostty.app'],
   kitty: ['--kitty', '/Applications/kitty.app'],
   iterm2: ['--iterm', '/Applications/iTerm.app'],
};
const known = Object.keys(BUNDLE_FLAGS);
const others = option('--apps', known.join(',')).split(',') as Other[];
for (const app of others) if (!known.includes(app)) throw new Error(`--apps: unknown app ${app}; have ${known.join(', ')}`);
if (new Set(others).size !== others.length) throw new Error('--apps: duplicate app');
/** The apps compared, Tern last. */
const APPS: App[] = [...others, 'tern'];
const save = option('--save', '');
if (save && !/^[\w-]+$/.test(save)) throw new Error('--save: expected letters, numbers, _ or -');
if (!existsSync(bin)) throw new Error(`no ${bin}: build it (cargo build --release -p tern) or pass --bin`);
/** Each compared app's bundle. */
const bundles = {} as Record<Other, string>;
for (const app of others) {
   const [flag, fallback] = BUNDLE_FLAGS[app];
   bundles[app] = resolve(option(flag, fallback));
   if (!existsSync(bundles[app])) throw new Error(`no ${bundles[app]}: pass ${flag}`);
}
// ---------------------------------------------------------------------------------------------
// What processes spend

const libc = dlopen('/usr/lib/libSystem.B.dylib', {
   proc_pid_rusage: { args: [FFIType.i32, FFIType.i32, FFIType.ptr], returns: FFIType.i32 },
   mach_timebase_info: { args: [FFIType.ptr], returns: FFIType.i32 },
});
const RUSAGE_INFO_V6 = 6;
/** `struct rusage_info_v6` (464 bytes) as words; user and system time are words 2 and 3. */
const rusage = new BigUint64Array(64);
const timebase = new Uint32Array(2);
libc.symbols.mach_timebase_info(ptr(timebase));
const [numer = 1, denom = 1] = timebase;

/** The CPU time (user + system, in mach ticks on Apple silicon) process `pid` has spent, in s. */
function cpu(pid: number) {
   if (libc.symbols.proc_pid_rusage(pid, RUSAGE_INFO_V6, ptr(rusage)) !== 0) throw new Error(`process ${pid} is gone`);
   const [, , user = 0n, system = 0n] = rusage;
   return (Number(user + system) * numer) / denom / 1e9;
}

/** GPU time per process so far (s): the `accumulatedGPUTime` of each Metal client it opened. */
async function gpu() {
   const registry = await $`ioreg -r -c IOAccelerator -l -w0 -d 2`.quiet().text();
   const times = new Map<number, number>();
   for (const client of registry.split('+-o ')) {
      const pid = Number(/"IOUserClientCreator" = "pid (\d+),/.exec(client)?.[1]);
      if (!pid) continue;
      let ns = 0;
      for (const [, time] of client.matchAll(/"accumulatedGPUTime"=(\d+)/g)) ns += Number(time);
      times.set(pid, (times.get(pid) ?? 0) + ns / 1e9);
   }
   return times;
}

/**
 * Processes by role: Ghostty's `ghostty`; kitty's `kitty`; iTerm2's `iterm2` and `server`; Tern's
 * `window` and `daemon`; `omp`.
 */
type Pids = Record<string, number>;
/** CPU and GPU seconds per role, at `at` (`performance.now()`). */
interface Sample {
   at: number;
   cpu: Record<string, number>;
   gpu: Record<string, number>;
}

async function sample(pids: Pids): Promise<Sample> {
   const at = performance.now();
   const cpus = Object.fromEntries(Object.entries(pids).map(([role, pid]) => [role, cpu(pid)]));
   const times = await gpu();
   return { at, cpu: cpus, gpu: Object.fromEntries(Object.entries(pids).map(([role, pid]) => [role, times.get(pid) ?? 0])) };
}

/** `after` less `before`, per role, and the total over `roles`. */
function spent(before: Record<string, number>, after: Record<string, number>, roles: string[]) {
   const each = Object.fromEntries(roles.map(role => [role, (after[role] ?? 0) - (before[role] ?? 0)]));
   return { total: roles.reduce((sum, role) => sum + (each[role] ?? 0), 0), each };
}

/** One poll of a trace: when (`performance.now()`), CPU seconds per role and their sum. */
interface Point {
   at: number;
   cpu: Record<string, number>;
   total: number;
}

/** The CPU seconds of `pids` from now on, polled every POLL_MS. */
class Trace {
   readonly points: Point[] = [];
   readonly #pids: Pids;

   constructor(pids: Pids) {
      this.#pids = pids;
      this.#read();
   }

   async poll() {
      await Bun.sleep(POLL_MS);
      this.#read();
   }

   /** The first point. */
   get start() {
      return this.points[0] ?? this.#read();
   }

   /** The last point at or before `at`. */
   at(at: number) {
      return this.points.findLast(point => point.at <= at) ?? this.start;
   }

   /**
    * Where the CPU went quiet for `ms` (no poll interval over `share` of a core) once `from` has
    * passed: the end of the last busy interval before that quiet, which may precede `from`.
    * Undefined until the trace shows such a stretch.
    */
   drawn(from: number, ms: number, share: number) {
      let busy = this.start.at;
      for (let i = 1; i < this.points.length; i++) {
         const { at: t0, total: c0 } = this.points[i - 1] ?? this.start;
         const { at: t1, total: c1 } = this.points[i] ?? this.start;
         if (c1 - c0 > (share * (t1 - t0)) / 1000) busy = t1;
         else if (t1 >= from && t1 - busy >= ms) return busy;
      }
      return undefined;
   }

   /**
    * The point where the app settled after `from` (see STEADY_MS): the start of the trace's last
    * two steady stretches. Undefined until the trace ends in two.
    */
   settled(from: number) {
      const end = this.points.at(-1) ?? this.start;
      const mid = this.at(end.at - STEADY_MS);
      const begin = this.at(mid.at - STEADY_MS);
      if (begin.at < from || begin === mid || mid === end) return undefined;
      const [first, second] = [rate(begin, mid).total, rate(mid, end).total];
      const margin = Math.max(STEADY_MARGIN, Math.max(first, second) / 4);
      const steady = first < STEADY_CEILING && second < STEADY_CEILING && Math.abs(first - second) <= margin;
      return steady ? begin : undefined;
   }

   #read() {
      const cpus: Record<string, number> = {};
      let total = 0;
      for (const role in this.#pids) {
         const seconds = cpu(this.#pids[role] ?? 0);
         cpus[role] = seconds;
         total += seconds;
      }
      const point = { at: performance.now(), cpu: cpus, total };
      this.points.push(point);
      return point;
   }
}

/** Cores busy between points `a` and `b`, per role and in all. */
function rate(a: Point, b: Point) {
   const seconds = (b.at - a.at) / 1000;
   const roles: Record<string, number> = {};
   for (const role in b.cpu) roles[role] = ((b.cpu[role] ?? 0) - (a.cpu[role] ?? 0)) / seconds;
   return { roles, total: (b.total - a.total) / seconds };
}

/** Polls `pids` until they settle (see STEADY_MS); throws after `ms`. */
async function settle(pids: Pids, ms = 60_000) {
   const trace = new Trace(pids);
   for (const end = performance.now() + ms; performance.now() < end; ) {
      await trace.poll();
      if (trace.settled(trace.start.at)) return;
   }
   throw new Error(`${Object.keys(pids).join('+')} never settled`);
}

// ---------------------------------------------------------------------------------------------
// The terminals

/** The apps Tern runs against. */
type Other = 'ghostty' | 'kitty' | 'iterm2';
type App = Other | 'tern';

/** A window's frame on screen (points, from the main display's top left). */
interface Frame {
   x: number;
   y: number;
   width: number;
   height: number;
}

/**
 * The main display (points), the inset of its visible area (menu bar, Dock) and the height of a
 * standard window's title bar.
 */
interface Display {
   width: number;
   height: number;
   scale: number;
   left: number;
   top: number;
   titlebar: number;
}

/** Where a terminal's window is and the grid it holds. */
interface Placement {
   /** The pane's grid, `rows cols`. */
   grid: string;
   frame: Frame;
   display: Display;
}

/** A terminal app in a window on this display, running window-bench.sh. */
interface Terminal extends Placement {
   app: App;
   /** Its processes by role. */
   pids: Pids;
   /** Has window-bench.sh carry out `verb arg`; its answer. */
   send(verb: string, arg?: string, ms?: number): Promise<string>;
   /** Ends the script and the app. */
   close(): Promise<void>;
   /** Kills the app's processes at once. */
   kill(): void;
}

/** Terminals open now and every scratch directory made, for Ctrl+C and the final sweep. */
const open = new Set<Terminal>();
const scratches = new Set<string>();
process.on('SIGINT', () => {
   for (const term of open) term.kill();
   restoreIterm();
   sweep();
   process.exit(130);
});

/** A fresh scratch directory; short, since it holds Unix sockets. */
function scratch() {
   const dir = mkdtempSync('/tmp/window-bench-');
   scratches.add(dir);
   return dir;
}

/** Removes every scratch directory. */
function sweep() {
   for (const dir of scratches) rmSync(dir, { recursive: true, force: true });
}

/** Sends `sig` to `pid`, if it still runs. */
function kill(pid: number, sig: NodeJS.Signals) {
   try {
      process.kill(pid, sig);
   } catch {
      // Gone already.
   }
}

/** Polls `probe` every `every` ms until it gives a value; throws `failure` after `ms`. */
async function until<T>(probe: () => T | undefined | Promise<T | undefined>, ms: number, failure: string, every = 5) {
   for (const end = performance.now() + ms; performance.now() < end; await Bun.sleep(every)) {
      const value = await probe();
      if (value !== undefined) return value;
   }
   throw new Error(failure);
}

/** The newest process whose command line matches `pattern`. */
function pgrep(pattern: string) {
   const pid = Number(Bun.spawnSync(['pgrep', '-n', '-f', '--', pattern]).stdout.toString().trim());
   return pid > 0 ? pid : undefined;
}

/** window-bench.sh's command line, taking commands through the FIFO `dir`/cmd. */
class Driver {
   readonly #dir: string;
   #sent = 0;

   constructor(dir: string) {
      this.#dir = dir;
      mkdirSync(dir, { recursive: true });
      Bun.spawnSync(['mkfifo', join(dir, 'cmd')]);
   }

   get command() {
      return ['/bin/bash', DRIVER, this.#dir];
   }

   /** Answer `n`, once the script gives it. */
   answer(n: number, ms = 30_000) {
      const file = join(this.#dir, String(n));
      return until(() => (existsSync(file) ? readFileSync(file, 'utf8').trim() : undefined), ms, `window-bench.sh never answered ${n}`);
   }

   async send(verb: string, arg = '', ms = 30_000) {
      const n = ++this.#sent;
      // Non-blocking: a script that isn't reading (between commands, or dead) fails the open
      // instead of hanging the harness.
      await until(
         () => {
            try {
               const fd = openSync(join(this.#dir, 'cmd'), constants.O_WRONLY | constants.O_NONBLOCK);
               writeSync(fd, `${n} ${verb} ${arg}\n`);
               closeSync(fd);
               return true;
            } catch (error) {
               if (error instanceof Error && 'code' in error && error.code === 'ENXIO') return undefined;
               throw error;
            }
         },
         ms,
         `window-bench.sh stopped reading commands (${verb})`,
      );
      return this.answer(n, ms);
   }
}

/** The on-screen frame of `pid`'s window, checked to lie on the main display, and that display. */
function frameOf(pid: number) {
   const jxa = `ObjC.import('CoreGraphics'); ObjC.import('AppKit');
      const windows = ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, $.kCGNullWindowID)));
      const main = $.NSScreen.screens.objectAtIndex(0);
      const [f, v] = [main.frame, main.visibleFrame];
      JSON.stringify({
         windows: windows.filter(w => w.kCGWindowOwnerPID === ${pid} && w.kCGWindowLayer === 0).map(w => w.kCGWindowBounds),
         display: { width: f.size.width, height: f.size.height, scale: main.backingScaleFactor, left: v.origin.x - f.origin.x, top: f.origin.y + f.size.height - v.origin.y - v.size.height,
            titlebar: $.NSWindow.frameRectForContentRectStyleMask($.NSMakeRect(0, 0, 100, 100), 1 /* titled */).size.height - 100 },
      });`;
   const run = Bun.spawnSync(['osascript', '-l', 'JavaScript', '-e', jxa]);
   const { windows, display }: { windows: { X: number; Y: number; Width: number; Height: number }[]; display: Display } = JSON.parse(run.stdout.toString());
   const [bounds] = windows;
   if (!bounds) throw new Error(`process ${pid} shows no window`);
   const frame = { x: bounds.X, y: bounds.Y, width: bounds.Width, height: bounds.Height };
   if (frame.x < 0 || frame.y < 0 || frame.x + frame.width > display.width || frame.y + frame.height > display.height) {
      throw new Error(`process ${pid}'s window at ${JSON.stringify(frame)} isn't wholly on the main display (${display.width}x${display.height})`);
   }
   return { frame, display };
}

const TERN_SETTINGS = ternSettings(scrollback);

/** The pane's grid once it has held still for a moment (and is `want`, if given). */
function gridOf(driver: Driver, app: App, want?: string) {
   let last = '';
   return until(
      async () => {
         const now = await driver.send('size');
         const held = now === last && (want === undefined || now === want);
         last = now;
         return held ? now : undefined;
      },
      10_000,
      `${app}'s grid never settled${want ? ` on ${want}` : ''}`,
      100,
   );
}

/** Tern at --window, on a private daemon, its pane running window-bench.sh in `dir`. */
async function openTern(dir: string): Promise<Terminal> {
   const driver = new Driver(join(dir, 'driver'));
   // The pane runs the script itself, as its shell: nothing is typed into a shell that keys
   // pressed elsewhere while the window takes focus could garble.
   const shell = join(dir, 'shell');
   writeFileSync(shell, `#!/bin/sh\nexec ${driver.command.map(quote).join(' ')}\n`, { mode: 0o755 });
   const config = join(dir, 'tern');
   mkdirSync(config, { recursive: true });
   writeFileSync(join(config, 'settings.json'), JSON.stringify({ ...TERN_SETTINGS, shell }));
   const control = join(dir, 'control.sock');
   const daemon = join(dir, 'daemon.sock');
   const log = join(dir, 'tern.log');
   // STENCIL_PERF would print frame reports.
   const { STENCIL_PERF: _printed, ...inherited } = process.env;
   const env = { ...inherited, TERN_DAEMON_SOCKET: daemon, TERN_CONFIG_DIR: config };
   const window = Bun.spawn([bin, '--control', control], { cwd: dir, env, stdout: 'ignore', stderr: Bun.file(log) });
   const ctl = (...command: string[]) => {
      const run = Bun.spawnSync([bin, 'ctl', '--control', control, ...command], { env });
      const reply = run.stdout.toString();
      if (run.exitCode !== 0 || reply.includes('"ok":false')) throw new Error(`tern ctl ${command.join(' ')}: ${reply.trim()} ${run.stderr.toString().trim()}`);
   };
   let closed = false;
   const term: Terminal = {
      app: 'tern',
      pids: { window: window.pid },
      grid: '',
      frame: { x: 0, y: 0, width: 0, height: 0 },
      display: { width: 0, height: 0, scale: 0, left: 0, top: 0, titlebar: 0 },
      send: (verb, arg, ms) => driver.send(verb, arg, ms),
      async close() {
         if (closed) return;
         closed = true;
         open.delete(term);
         await Promise.race([driver.send('exit', '', 3000).catch(() => undefined), Bun.sleep(3000)]);
         try {
            ctl('quit');
         } catch {
            window.kill();
         }
         await Promise.race([window.exited, Bun.sleep(10_000)]);
         term.kill();
      },
      kill() {
         open.delete(term);
         window.kill('SIGKILL');
         // Killed outright, the daemon writes no state file into the scratch directory.
         Bun.spawnSync(['pkill', '-KILL', '-f', '--', `daemon --socket ${daemon}`]);
      },
   };
   open.add(term);
   try {
      await until(() => existsSync(control) || undefined, 30_000, 'Tern never opened its control socket', 20);
      ctl('size', width, height);
      await driver.answer(0);
      term.grid = await gridOf(driver, 'tern');
      term.pids.daemon = await until(() => pgrep(`daemon --socket ${daemon}`), 10_000, 'no Tern daemon');
      Object.assign(term, frameOf(window.pid));
      return term;
   } catch (error) {
      const tail = existsSync(log) ? readFileSync(log, 'utf8').trimEnd().split('\n').slice(-8).join('\n') : '';
      await term.close();
      throw new Error(`${error instanceof Error ? error.message : String(error)}\ntern.log:\n${tail}`);
   }
}

/**
 * The harness's environment without what names the terminal it runs in, for the apps `open`
 * starts (it hands its environment on): each sets its own, as when started from the Dock.
 */
const APP_ENV: Record<string, string | undefined> = {};
for (const name in process.env) {
   if (!/^(TERM|TERM_PROGRAM|TERM_PROGRAM_VERSION|TERM_SESSION_ID|TERM_FEATURES|TERMINFO|TERMINFO_DIRS|COLORTERM)$|^(TERN|KITTY|ITERM|GHOSTTY|WEZTERM)_|^LC_TERMINAL/.test(name)) APP_ENV[name] = process.env[name];
}

const ITERM_DOMAIN = 'com.googlecode.iterm2';
/**
 * The user's iTerm2 preferences (a `defaults export`, or null when there were none) and the
 * iTerm2 state directories that didn't exist, kept while the benchmark owns the domain.
 */
const ITERM_RESTORE = join(OUT, 'iterm2-restore.json');
/** Where iTerm2 keeps state outside its preferences domain. */
const ITERM_STATE = ['Library/Application Support/iTerm2', 'Library/Caches/com.googlecode.iterm2', '.config/iterm2'];

/** Sets the user's iTerm2 preferences aside, refusing while iTerm2 runs; restoreIterm undoes it. */
function takeIterm() {
   restoreIterm();
   if (pgrep(`${bundles.iterm2}/Contents/MacOS/iTerm2`)) throw new Error('iTerm2 is running: quit it first (the benchmark takes its preferences over while it runs)');
   const exported = Bun.spawnSync(['defaults', 'export', ITERM_DOMAIN, '-']);
   // An empty domain is as good as none.
   const prefs = exported.exitCode === 0 && exported.stdout.includes('<key>') ? exported.stdout.toString() : null;
   const made = ITERM_STATE.map(path => join(homedir(), path)).filter(path => !existsSync(path));
   mkdirSync(OUT, { recursive: true });
   writeFileSync(ITERM_RESTORE, JSON.stringify({ prefs, made }));
}

/** Puts back the user's iTerm2 preferences that takeIterm (this run's or a dead one's) set aside. */
function restoreIterm() {
   if (!existsSync(ITERM_RESTORE)) return;
   const { prefs, made }: { prefs: string | null; made: string[] } = JSON.parse(readFileSync(ITERM_RESTORE, 'utf8'));
   Bun.spawnSync(['defaults', 'delete', ITERM_DOMAIN]);
   if (prefs === null) {
      // A moment after `defaults delete`, cfprefsd writes the domain's file back holding an empty
      // dictionary; once it has, the file goes too.
      const file = join(homedir(), 'Library', 'Preferences', `${ITERM_DOMAIN}.plist`);
      const end = performance.now() + 3000;
      while (performance.now() < end && Bun.spawnSync(['plutil', '-convert', 'json', '-o', '-', file]).stdout.toString().trim() !== '{}') Bun.sleepSync(50);
      rmSync(file, { force: true });
   } else if (Bun.spawnSync(['defaults', 'import', ITERM_DOMAIN, '-'], { stdin: Buffer.from(prefs) }).exitCode !== 0) {
      throw new Error(`couldn't put iTerm2's preferences back: they wait in ${ITERM_RESTORE}`);
   }
   for (const path of made) rmSync(path, { recursive: true, force: true });
   rmSync(ITERM_RESTORE);
}

/** The nearest ancestor of `pid` whose executable path matches `name`. */
function ancestor(pid: number, name: RegExp) {
   for (let at = pid; ; ) {
      const [, ppid = '', comm = ''] = /^\s*(\d+)\s+(.*)$/.exec(Bun.spawnSync(['ps', '-o', 'ppid=,comm=', '-p', String(at)]).stdout.toString().trim()) ?? [];
      if (at !== pid && name.test(comm)) return at;
      at = Number(ppid);
      if (at <= 1) throw new Error(`process ${pid} has no ancestor matching ${name}`);
   }
}

/**
 * `app` (not Tern) on Tern's grid with its window where Tern's was, running window-bench.sh in
 * `dir`, started through `open`.
 */
async function openApp(app: Other, dir: string, tern: Placement): Promise<Terminal> {
   const driver = new Driver(join(dir, 'driver'));
   // From the top left of the main display's visible area.
   const [x, y] = [tern.frame.x - tern.display.left, tern.frame.y - tern.display.top];
   /** `open`'s options and the app's arguments; a pattern that finds this instance's process. */
   let launch: { options: string[]; args: string[]; pattern: string };
   if (app === 'ghostty') {
      // --working-directory names this instance's process; harmless otherwise.
      const args = [...ghosttyFlags(scrollback, tern.grid), `--window-position-x=${x}`, `--window-position-y=${y}`, `--working-directory=${dir}`, '-e', ...driver.command];
      launch = { options: [], args, pattern: `--working-directory=${dir}` };
   } else if (app === 'kitty') {
      const config = join(dir, 'kitty');
      mkdirSync(config);
      // The content's top left, from the main display's top left.
      const position = `--position=${tern.frame.x}x${tern.frame.y + tern.display.titlebar}`;
      const args = [...kittyFlags(scrollback, tern.grid), position, `--directory=${dir}`, ...driver.command];
      launch = { options: ['--env', `KITTY_CONFIG_DIRECTORY=${config}`], args, pattern: `--directory=${dir}` };
   } else {
      // The pane runs the script as its command: one path, nothing for iTerm2 to split.
      const shell = join(dir, 'shell');
      writeFileSync(shell, `#!/bin/sh\nexec ${driver.command.map(quote).join(' ')}\n`, { mode: 0o755 });
      const prefs = join(dir, 'iterm2.plist');
      writeFileSync(prefs, JSON.stringify(itermPrefs(bundles.iterm2, scrollback, tern.grid, shell)));
      Bun.spawnSync(['defaults', 'delete', ITERM_DOMAIN]);
      for (const command of [['plutil', '-convert', 'xml1', prefs], ['defaults', 'import', ITERM_DOMAIN, prefs]]) {
         const run = Bun.spawnSync(command);
         if (run.exitCode !== 0) throw new Error(`${command.join(' ')}: ${run.stderr.toString().trim()}`);
      }
      // An argument iTerm2 only files under its defaults for this launch, naming its process.
      launch = { options: [], args: ['-WindowBenchDir', dir], pattern: `-WindowBenchDir ${dir}` };
   }
   const opened = Bun.spawnSync(['open', '-n', '-a', bundles[app], ...launch.options, '--args', ...launch.args], { env: APP_ENV });
   if (opened.exitCode !== 0) throw new Error(`open ${bundles[app]}: ${opened.stderr.toString().trim()}`);
   const pid = await until(() => pgrep(launch.pattern), 15_000, `${app} never started`, 25);
   let closed = false;
   const term: Terminal = {
      app,
      pids: { [app]: pid },
      grid: '',
      frame: { x: 0, y: 0, width: 0, height: 0 },
      display: tern.display,
      send: (verb, arg, ms) => driver.send(verb, arg, ms),
      async close() {
         if (closed) return;
         closed = true;
         open.delete(term);
         await Promise.race([driver.send('exit', '', 3000).catch(() => undefined), Bun.sleep(3000)]);
         const gone = () => {
            for (const role in term.pids) {
               try {
                  process.kill(term.pids[role] ?? 0, 0);
                  return undefined;
               } catch {
                  // This one has quit.
               }
            }
            return true;
         };
         await until(gone, 10_000, '', 50).catch(() => term.kill());
      },
      kill() {
         open.delete(term);
         for (const role in term.pids) kill(term.pids[role] ?? 0, 'SIGKILL');
      },
   };
   open.add(term);
   try {
      await driver.answer(0);
      if (app === 'iterm2') {
         term.pids.server = ancestor(await until(() => pgrep(`${DRIVER} ${join(dir, 'driver')}`), 5000, 'no window-bench.sh'), /iTermServer/);
         const move = join(dir, 'move.sh');
         writeFileSync(move, `printf '\\033[3;${x};${y}t'\n`);
         await driver.send('run', move);
      }
      // Ghostty sizes its window once the command runs.
      term.grid = await gridOf(driver, app, tern.grid);
      Object.assign(term, frameOf(pid));
      return term;
   } catch (error) {
      await term.close();
      throw error;
   }
}

/** Tern's window at --window, which the other apps then copy: its grid, frame and display. */
async function calibrate(): Promise<Placement> {
   const dir = scratch();
   try {
      const { grid, frame, display } = await openTern(dir);
      return { grid, frame, display };
   } finally {
      for (const term of open) await term.close();
      rmSync(dir, { recursive: true, force: true });
   }
}

/** `app` in a fresh window in `dir`, on the calibrated grid. */
async function launch(app: App, dir: string, placement: Placement) {
   const term = app === 'tern' ? await openTern(dir) : await openApp(app, dir, placement);
   if (term.grid !== placement.grid) {
      await term.close();
      throw new Error(`${app} came up on the grid ${term.grid}, not ${placement.grid}`);
   }
   return term;
}

/** This machine, its main display and the apps compared, for the results. */
async function setup(placement: Placement) {
   const text = (...command: string[]) => Bun.spawnSync(command).stdout.toString().trim();
   return {
      date: new Date().toISOString(),
      machine: `${text('sysctl', '-n', 'hw.model')}, ${text('sysctl', '-n', 'machdep.cpu.brand_string')}, macOS ${text('sw_vers', '-productVersion')}`,
      display: placement.display,
      window: { width: Number(width), height: Number(height) },
      grid: placement.grid,
      scrollback,
      apps: APPS,
      tern: { bin, sha256: await sha256(bin), settings: TERN_SETTINGS },
      ...Object.fromEntries(
         others.map(app => {
            const at = bundles[app];
            const version =
               app === 'ghostty'
                  ? text(join(at, 'Contents', 'MacOS', 'ghostty'), '+version').split('\n')[0]
                  : app === 'kitty'
                    ? // `kitty 0.51.1 created by Kovid Goyal`
                      text(join(at, 'Contents', 'MacOS', 'kitty'), '--version').split(' created by ')[0]
                    : `iTerm2 ${text('plutil', '-extract', 'CFBundleShortVersionString', 'raw', '-o', '-', join(at, 'Contents', 'Info.plist'))}`;
            return [app, { app: at, version }];
         }),
      ),
   };
}

function median(values: number[]) {
   const sorted = values.toSorted((a, b) => a - b);
   const mid = Math.floor(sorted.length / 2);
   return sorted.length % 2 === 1 ? (sorted[mid] ?? NaN) : ((sorted[mid - 1] ?? NaN) + (sorted[mid] ?? NaN)) / 2;
}

/** Writes `result` to target/window-bench/<name>.json, and to <name>-<--save>.json. */
function write(name: string, result: unknown) {
   mkdirSync(OUT, { recursive: true });
   const json = `${JSON.stringify(result, null, 2)}\n`;
   writeFileSync(join(OUT, `${name}.json`), json);
   if (save) writeFileSync(join(OUT, `${name}-${save}.json`), json);
   console.error(`every sample: ${join(OUT, `${name}.json`)}`);
}

// ---------------------------------------------------------------------------------------------
// stream

/** OSC numbers whose effects stay in the window: titles, cwd, hyperlinks, pointer shapes, shell marks. */
const WINDOW_OSC: Record<string, true> = { 0: true, 1: true, 2: true, 7: true, 8: true, 22: true, 133: true };

/**
 * The `osc` corpus as a window can take it: OSCs that reach past the window (notifications,
 * clipboard, palette queries…) dropped, and the bytes of the rest outside printable ASCII made
 * `?`, so no control cuts a string short and lets its BEL ring.
 */
async function quietOsc(mib: number) {
   const path = corpusPath('osc-quiet', mib);
   if (existsSync(path)) return path;
   const input = new Uint8Array(await Bun.file(await corpus('osc', mib)).arrayBuffer());
   const output = new Uint8Array(input.length);
   const latin1 = new TextDecoder('latin1');
   let length = 0;
   // The generator writes `ESC ] payload BEL` back to back, payloads free of ESC and BEL.
   for (let at = 0; at < input.length; ) {
      if (input[at] !== 0x1b || input[at + 1] !== 0x5d) throw new Error(`osc corpus: no OSC at byte ${at}`);
      const end = input.indexOf(0x07, at + 2);
      if (end < 0) break;
      const payload = input.subarray(at + 2, end);
      at = end + 1;
      const number = /^(\d+)(?:;|$)/.exec(latin1.decode(payload.subarray(0, 8)))?.[1];
      if (number !== undefined && !WINDOW_OSC[number]) continue;
      output[length++] = 0x1b;
      output[length++] = 0x5d;
      for (const byte of payload) output[length++] = byte >= 0x20 && byte < 0x7f ? byte : 0x3f;
      output[length++] = 0x07;
   }
   await Bun.write(path, output.subarray(0, length));
   return path;
}

/** One stream into one app, per role. */
interface StreamRun {
   /** Until the app had drawn the stream, and until `cat` returned (s). */
   seconds: number;
   cat: number;
   /** CPU seconds until drawn (`stream`), and what the app deferred past that until it settled, beyond idling. */
   cpu: { stream: Record<string, number>; deferred: Record<string, number> };
   /** GPU seconds, deferred work included, idling after the stream not. */
   gpu: Record<string, number>;
   /** Cores and GPUs busy once the app settled on the screen the stream left. */
   idle: { cpu: Record<string, number>; gpu: Record<string, number> };
}

/** The sum of `each`'s values. */
const sum = (each: Record<string, number>) => Object.values(each).reduce((total, value) => total + value, 0);

/** Streams `path` into `term` once. */
async function streamOnce(term: Terminal, path: string): Promise<StreamRun> {
   await term.send('clear');
   await settle(term.pids);
   const before = await sample(term.pids);
   const trace = new Trace(term.pids);
   let returned: number | undefined;
   let failed: unknown;
   const cat = term.send('cat', path, 600_000).then(
      () => {
         returned = performance.now();
      },
      error => {
         failed = error;
      },
   );
   let drawn: number | undefined;
   let settled: Point | undefined;
   for (const deadline = performance.now() + 600_000; !settled; ) {
      if (performance.now() > deadline) throw new Error(`${term.app} never settled after the stream`);
      await trace.poll();
      if (failed) throw failed;
      if (returned === undefined) continue;
      drawn ??= trace.drawn(returned, DRAWN_MS, DRAWN_SHARE);
      if (drawn !== undefined) settled = trace.settled(drawn);
   }
   await cat;
   if (drawn === undefined || returned === undefined) throw new Error('settled before drawn');
   const last = trace.points.at(-1) ?? settled;
   // The GPU it spends settled, over one more stretch.
   const after = await sample(term.pids);
   await Bun.sleep(STEADY_MS);
   const later = await sample(term.pids);
   const roles = Object.keys(term.pids);
   const per = (value: (role: string) => number) => Object.fromEntries(roles.map(role => [role, value(role)]));
   const gpuSeconds = (later.at - after.at) / 1000;
   const idle = { cpu: rate(settled, last).roles, gpu: per(role => ((later.gpu[role] ?? 0) - (after.gpu[role] ?? 0)) / gpuSeconds) };
   const { start } = trace;
   const done = trace.at(drawn);
   // Past `done`, idling is the screen's cost, not the stream's: only work above it counts.
   const lag = (settled.at - done.at) / 1000;
   const tail = (after.at - drawn) / 1000;
   return {
      seconds: (drawn - start.at) / 1000,
      cat: (returned - start.at) / 1000,
      cpu: {
         stream: per(role => (done.cpu[role] ?? 0) - (start.cpu[role] ?? 0)),
         deferred: per(role => Math.max(0, (settled.cpu[role] ?? 0) - (done.cpu[role] ?? 0) - (idle.cpu[role] ?? 0) * lag)),
      },
      gpu: per(role => Math.max(0, (after.gpu[role] ?? 0) - (before.gpu[role] ?? 0) - (idle.gpu[role] ?? 0) * tail)),
      idle,
   };
}

async function stream() {
   const mib = integer('--size', '32', 1);
   const runs = integer('--runs', '3', 1);
   const warmup = integer('--warmup', '1', 0);
   const names = option('--corpus', Object.keys(CORPORA).join(',')).split(',');
   for (const name of names) if (!CORPORA[name]) throw new Error(`unknown corpus ${name}; have ${Object.keys(CORPORA).join(', ')}`);
   if (new Set(names).size !== names.length) throw new Error('--corpus: duplicate corpus');
   const corpora: Record<string, { path: string; bytes: number; sha256: string }> = {};
   for (const name of names) {
      const path = name === 'osc' ? await quietOsc(mib) : await corpus(name, mib);
      corpora[name] = { path, bytes: Bun.file(path).size, sha256: await sha256(path) };
   }
   const placement = await calibrate();
   const about = await setup(placement);
   console.error(`stream: ${names.join(', ')} (${mib} MiB) in ${APPS.join(', ')}, ${warmup} warmup + ${runs} runs per app; grid ${placement.grid} (rows cols), ${about.machine}`);
   const samples: Record<string, Partial<Record<App, StreamRun[]>>> = {};
   const frames: Record<string, Partial<Record<App, Frame>>> = {};
   for (const [i, name] of names.entries()) {
      const { path, bytes } = corpora[name] ?? { path: '', bytes: 0 };
      const runsOf: Partial<Record<App, StreamRun[]>> = {};
      const framesOf: Partial<Record<App, Frame>> = {};
      samples[name] = runsOf;
      frames[name] = framesOf;
      // The apps take turns going first.
      const first = i % APPS.length;
      for (const app of [...APPS.slice(first), ...APPS.slice(0, first)]) {
         const dir = scratch();
         try {
            const term = await launch(app, dir, placement);
            framesOf[app] = term.frame;
            for (let run = -warmup; run < runs; run++) {
               const measured = await streamOnce(term, path);
               if (run >= 0) (runsOf[app] ??= []).push(measured);
               const label = run < 0 ? 'warmup' : `run ${run + 1}/${runs}`;
               const { cpu, gpu, idle } = measured;
               console.error(
                  `${name} ${app} ${label}: ${(bytes / 1e6 / measured.seconds).toFixed(1)} MB/s, CPU ${sum(cpu.stream).toFixed(3)} s + ${sum(cpu.deferred).toFixed(3)} s deferred, GPU ${(sum(gpu) * 1000).toFixed(1)} ms, idle after ${(sum(idle.cpu) * 100).toFixed(1)} % of a core`,
               );
            }
         } finally {
            for (const term of open) await term.close();
            rmSync(dir, { recursive: true, force: true });
         }
      }
   }

   type Medians = { mbps: number; cpu: number; deferred: number; gpu: number; idle: number };
   const medians: Record<string, Partial<Record<App, Medians>>> = {};
   const columns = (label: string) => APPS.map(app => `${app} ${label}`);
   const header = ['corpus', 'MB', ...columns('MB/s'), ...others.map(app => `tern/${app}`), ...columns('CPU s (deferred)')];
   console.log([...header, ...columns('GPU ms'), ...columns('idle after %')].join('\t'));
   for (const name of names) {
      const bytes = corpora[name]?.bytes ?? 0;
      // In APPS' order, Tern last.
      const rows: Medians[] = APPS.map(app => {
         const runsOf = samples[name]?.[app] ?? [];
         return {
            mbps: bytes / 1e6 / median(runsOf.map(run => run.seconds)),
            cpu: median(runsOf.map(run => sum(run.cpu.stream) + sum(run.cpu.deferred))),
            deferred: median(runsOf.map(run => sum(run.cpu.deferred))),
            gpu: median(runsOf.map(run => sum(run.gpu))),
            idle: median(runsOf.map(run => sum(run.idle.cpu))),
         };
      });
      medians[name] = Object.fromEntries(APPS.map((app, k) => [app, rows[k]]));
      const tern = rows.at(-1)?.mbps ?? NaN;
      const cells = [name, (bytes / 1e6).toFixed(1), ...rows.map(m => m.mbps.toFixed(1)), ...rows.slice(0, -1).map(m => `${(tern / m.mbps).toFixed(3)}×`)];
      cells.push(...rows.map(m => `${m.cpu.toFixed(3)} (${m.deferred.toFixed(3)})`), ...rows.map(m => (m.gpu * 1000).toFixed(1)), ...rows.map(m => (m.idle * 100).toFixed(1)));
      console.log(cells.join('\t'));
   }
   write('stream', { scenario: 'stream', ...about, mib, runs, warmup, corpora, frames, medians, samples });
}

// ---------------------------------------------------------------------------------------------
// omp

/** What the turn asks; the fake model answers it. */
const PROMPT = 'Walk me through how a surface frame reaches the screen.';
/** The turn's tool calls, a reply each before the answer; they only read this repository. */
const TOOLS = [
   { name: 'grep', args: { i: 'Finding surface ids', pattern: 'SurfaceId', path: 'lib/term/src' } },
   { name: 'read', args: { i: 'Reading the surface model', path: 'lib/term/src/surface/mod.rs' } },
   { name: 'bash', args: { i: 'Listing recent commits', command: 'git log --oneline -n 40' } },
   { name: 'read', args: { i: 'Reading the frame ops', path: 'lib/term/src/surface/doc.rs' } },
   { name: 'grep', args: { i: 'Finding the wire parser', pattern: 'fn parse', path: 'lib/term/src/surface' } },
   { name: 'bash', args: { i: 'Sizing the surface code', command: 'wc -l lib/term/src/surface/*.rs' } },
];
/** Characters of thinking and of text each reply streams, and of the answer. */
const THINKING = 600;
const TEXT = 800;
const ANSWER = 5000;
/** Where omp runs and the renderer it picks there. */
const OMP: Record<string, { app: App; env: Record<string, string> }> = {
   ghostty: { app: 'ghostty', env: {} },
   kitty: { app: 'kitty', env: {} },
   iterm2: { app: 'iterm2', env: {} },
   'tern-tui': { app: 'tern', env: { PI_TUI_NATIVE: '0' } },
   'tern-tsp': { app: 'tern', env: {} },
};

/**
 * The Markdown the turn streams, as whole blocks (paragraphs, lists, tables, code fences): the
 * opening of the Tern Surface Protocol's design spec as it stood when this benchmark began, as
 * much as the replies and the answer take, so every run streams the same text.
 */
const SPEC: string[] = [
   '# Tern Surface Protocol (TSP)',
   '**Status:** design, v1 draft. **Scope:** omp (`/work/pi`) running in Tern (`app/tern`), and in any other app built on `stencil-term` + `stencil-termview`.',
   'TSP lets a terminal program describe its UI as a tree of semantic components. The terminal lays that tree out, draws it and animates it natively. A program that speaks TSP stops painting cells: no box-drawing glyphs, no background-filled padding, no wrap or truncation math, no spinner or shimmer timers, and no resize replay. It sends *what* is on screen, such as "a bash tool card, pending, whose output is these ANSI bytes, collapsed to 10 lines", and Tern decides *how* it looks.',
   '## 1. Decisions',
   '| Question | Decision | Why |\n| --- | --- | --- |\n| At what level does omp describe its UI? | **A closed vocabulary of generic components** (card, text spans, markdown, code, diff, ANSI output, list, editor, status bar, spinner, …). Every node can carry a `role` (`omp.tool.bash`) that styling can target. | omp\'s agent-event model (`AgentSessionEvent`/`SessionEntry`, what collab-web renders) would force Tern to re-implement ~50 tool renderers, ~90 overlays and the status line, and to track every omp release. A component vocabulary keeps omp the authority on *what* to show while Tern owns *how*, and it works for any TUI, not only omp. |\n| Transport | **In-band APC on the pty** (`ESC _ tsp;… ESC \\`; into a Windows ConPTY, OSC 877, §2.1.1). | Works over ssh. It stays ordered with every other byte the program writes. The Tern daemon (`app/tern/src/daemon`) already tees raw pty bytes and snapshots the screen, so surfaces persist and re-attach with no second channel. omp already has an APC protocol with the same shape (the Glyph Protocol, `packages/tui/src/glyph-protocol.ts`, `ESC _ 25a1;…`). |\n| Encoding | **UTF-8 JSON** in the APC body; base64 only for binary blobs. | JSON escapes every control character (`\\u001b`, `\\u0007`), so a body can never contain ESC or BEL. `stencil-term` treats 8-bit `0x9C` inside a string as payload, not a terminator (`lib/term/src/parser.rs` test `osc_terminators`), so raw UTF-8 is safe. JSON is also debuggable and native to omp. |\n| Who owns layout? | **Tern.** The program never measures text and never learns the width in cells, except for the fallback node (§8.12). | This is the whole point. |\n| Who owns animation? | **Tern.** Nodes declare motion (`spinner`, `shimmer`, `elapsed`); Tern runs the clock and honors Reduce Motion. | omp\'s frame timers (`Loader` at 30 fps, `shimmer.ts`, the thinking starburst) disappear, and so does their render traffic. |\n| Who owns state and input? | **The program.** Keys still reach omp as pty input (kitty keyboard protocol). The editor, vim mode, kill ring, autocomplete and selection lists stay omp\'s state machines, rendered by Tern from state omp sends. Pointer actions come back as structured events. | omp\'s input logic is large and correct. Moving it would fork behavior and add nothing the user sees. |\n| Can content that scrolled out of view still change? | **Yes. Every node stays addressable by id for the surface\'s lifetime, wherever it sits: viewport, scrollback, or collapsed.** The protocol has no "final" rows. `settle` is a performance hint the next op on the node undoes. Grid rows (non-surface bytes) keep normal terminal semantics. | A description can be updated in place. Examples: a tool card finishing long after it scrolled away, `Ctrl+O` expanding every tool in the whole transcript, rewind/branch replacing past entries, late diagnostics attaching to an old edit, reactions on an old message, and theme or width changes relaying out history. None of these is possible with ANSI rows. |\n| Who owns view-only state? | **Tern**, for things like collapse, hover and scroll position. It notifies the program so omp can mirror the state (e.g. `Ctrl+O` "expand all"). | Local toggles need no round-trip. |\n| Theme | **The program\'s theme wins by default.** omp sends its palette (every theme token, dark and light variants) with the surface before the first frame. Tern colors that surface\'s tokens, tones and card tints from it. A user setting switches back to Tern\'s own theme (§10). | omp users chose their omp theme. A native surface that ignored it would look like a different app. Tern\'s theme still owns the window chrome around the pane. |\n| Fallback | Negotiated per kind. A kind Tern doesn\'t list falls back to pre-rendered ANSI rows inside the surface (`rows`, §8.12). A terminal without TSP gets today\'s ANSI renderer, unchanged. | Lets omp migrate component by component. The default omp screens must end with zero `rows` nodes (tracked by a debug counter, §15). |',
   '```mermaid\nflowchart LR\n  subgraph omp["omp (/work/pi)"]\n    C[Components<br/>describe → Node] --> R[native/reconcile.ts<br/>diff → ops]\n    R --> E[native/backend.ts<br/>frames, credits, blobs]\n    I[StdinBuffer] -->|tsp;e events| E\n    I -->|keys| F[focused component]\n  end\n  E -->|"APC tsp;f frames (pty out)"| D\n  subgraph tern["Tern"]\n    D[daemon: stencil-term Screen<br/>parses APC → Surface doc<br/>snapshot/attach] -->|raw bytes tee| S[window: Screen + Surface doc]\n    S --> V[stencil-surface<br/>doc → stencil-ui DOM + CSS]\n    V --> T[termview segments<br/>grid rows ⇄ surface blocks]\n    T -->|"APC tsp;e events (pty in)"| D\n  end\n```',
   '## 2. Transport',
   '### 2.1 Framing',
   '```\nESC _ tsp ; <verb> [; <key>=<value>]* ; <body> ESC \\\n```',
   '- `verb` is one letter (table below). `key=value` parameters are ASCII and never contain `;`. `body` is UTF-8 JSON, or base64 for `b`.\n- Only 7-bit `ESC \\` terminates. Senders never emit BEL-terminated TSP.\n- **Chunking.** A body larger than the negotiated `apc` limit (default 65 536 bytes; `stencil-term` abandons strings over `MAX_ESCAPE_CODE_LENGTH` = 262 144, `parser.rs:44`) is split across messages with the same verb. Parameters are `c=<chunk-id>`, a program-chosen token, and `m=1` on every chunk except the last. The receiver joins the bodies byte-wise before parsing. A chunk sequence interrupted by any other TSP message with the same `c`, by RIS, or by 1 s of inactivity is dropped, and the program receives an `error` event.\n- Unknown verbs and unknown JSON fields are ignored in both directions. New fields are optional forever; incompatible changes bump the protocol version (§3).',
   '| Verb | Direction | Meaning |\n| --- | --- | --- |\n| `q` | program → terminal | query (hello, blob presence) |\n| `o` | program → terminal | open a surface |\n| `f` | program → terminal | frame: an atomic batch of document ops |\n| `b` | program → terminal | blob chunk (base64) |\n| `t` | program → terminal | program palette (optional, §10) |\n| `x` | program → terminal | close a surface |\n| `r` | terminal → program | reply to `q` |\n| `e` | terminal → program | event (ack, pointer, toggle, resize, error, …) |',
   'Terminal → program messages travel on the pty\'s *input* side, like DA or OSC 11 replies. omp\'s `StdinBuffer` already reassembles APC strings up to 16 MiB (`packages/tui/src/stdin-buffer.ts:60`) before they reach key handling.',
   '#### 2.1.1 Windows: OSC 877 on a ConPTY\'s input',
   'On Windows the pty is a ConPTY, whose host (`OpenConsole.exe`/conhost) sits between Tern and the program in both directions.',
   '- **Terminal → program.** ConPTY\'s VT input parser discards SOS, PM and APC strings (microsoft/terminal `src/terminal/parser/stateMachine.cpp`, `StateMachine::_EventSosPmApcString`), so `ESC _ tsp;…` input never reaches the program. It passes every OSC string through raw (`InputStateMachineEngine::ActionOscDispatch` returns false and the string is flushed with `WriteStringRaw`). Tern therefore writes terminal → program messages into a ConPTY as',
   '  ```\n  ESC ] 877 ; tsp ; <verb> [; <key>=<value>]* ; <body> ESC \\\n  ```',
   '  with the body byte-identical except for U+0080–U+009F: the parser takes C1 controls inside the string and U+009C would end it, so those code points (only ever inside a JSON string) travel as their JSON escapes `\\u0080`…`\\u009f`. `stencil-term` rewrites the stream in the ConPTY\'s input writer (`lib/term/src/pty/conpty_input.rs`), so screen replies, events and daemon-forwarded input are all covered and everything else is untouched. omp accepts both framings (and a BEL-terminated OSC 877) and hands the message on in APC form. 877 is only ever terminal → program; Tern never parses it in program output. Terminals on macOS and Linux keep APC.\n- **Program → terminal.** Messages stay APC. The inbox conhost of Windows re-renders the program\'s output and drops APC, so TSP needs the ConPTY that Tern bundles (`conpty.dll` and `OpenConsole.exe` from NuGet `Microsoft.Windows.Console.ConPTY`, installed next to `tern.exe`, which `portable-pty` loads in preference to the system one). That host writes the program\'s VT output to the terminal verbatim (`src/host/_stream.cpp`, `WriteCharsVT`) and leaves queries such as DA1 to the terminal, so the hello and its DA1 sentinel (§3) reach Tern in order and are answered in order. Without it, omp\'s hello goes unanswered, DA1 resolves the probe to no support and omp renders rows.',
   '### 2.2 Example',
   'A frame that appends streamed markdown and marks a tool card done:',
   '```\nESC _ tsp;f;{"sf":"s1","s":812,"ops":[["text","a41","append"," and then the parser"],["set","t9",{"tone":"success","status":"done","took":1840}]]} ESC \\\n```',
   '## 3. Handshake and capability negotiation',
   '1. **Detection.** omp writes the hello query followed by a DA1 sentinel. This is the pattern `ProcessTerminal` already uses for the kitty keyboard, OSC 11 and Glyph Protocol probes (`packages/tui/src/terminal.ts` DA1 sentinel owners).',
   '   ```\n   ESC _ tsp;q;{"q":"hello","v":[1],"app":"omp","features":["edit","undo","send"],"ver":"14.2.0"} ESC \\   ESC [ c\n   ```',
   '   `features` names what the program handles beyond v1: `edit`, it applies `edit` events (§11.3), so the terminal may keep a native selection in its editors (§8.5); `undo`, it applies `undo` events, so the terminal may take the undo key in them; `send`, it atomically submits supplied text through a composer\'s normal submission path (§11.3). `send` advertises capability, not startup readiness: the addressed `editor`/`input` must also report `sendable:true` (§8.5). A snapshot\'s replayed hello keeps the features.',
   '   A terminal that answers DA1 without a `tsp;r` reply first doesn\'t support TSP. omp keeps its ANSI renderer.',
   '   `app` names the program. While any of its surfaces is open, Tern shows that program as the pane\'s (the Deck icon on its tab and in the ⌘K palette), even in a window that attached after the command started and never saw its command line. A screen snapshot replays the hello first, so the name survives (§14).',
   '   **Optimistic start.** When the environment names Tern (`TERM_PROGRAM=tern`, item 3), outside a multiplexer and without `PI_TUI_NATIVE=0`, omp doesn\'t wait for the reply: its very first frame is `o` + `f`, sent on assumed v1 capabilities (every kind, the default `apc` and `credits`, `cols` from the terminal size, `dark` from what omp already detected, `reduceMotion` false). It takes raw input at once so the query goes out alongside the first frame and Tern\'s events aren\'t echoed by a cooked tty. The handshake still decides: the reply\'s `kinds`, `apc`, `credits`, `cell` and appearance replace the assumptions when it arrives (components re-describe, so missing kinds fall back); a DA1 answer without a reply, or no reply within 1 s of responsive event loop, closes the surface (`x`, `keep:false`) and repaints with the ANSI renderer, logging why. Without the variable (ssh, other terminals), omp paints ANSI until the reply switches it.\n2. **Reply.**',
   '   ```json\n   {"r":"hello","v":1,"term":"tern","ver":"0.1.0",\n    "kinds":["col","row","card","text","md","code","diff","ansi","spinner","shimmer","elapsed","progress","list","item","table","tree","kv","tabs","editor","input","status","seg","overlay","toast","badge","kbd","icon","image","math","rule","rows"],\n    "features":["blobs","settle","adopt","dock","program-palette","reduce-motion","aside","scroll"],\n    "apc":65536,"credits":2,\n    "cols":120,"cell":{"w":8,"h":17},"dark":true,"reduceMotion":false}\n   ```',
   '   `kinds` drives per-kind fallback. `features` names behavior a kind alone doesn\'t imply (`aside`: §4.3; `scroll`: the `scroll` op, §5.1). `cols` and `cell` exist only so `rows` fallback and ANSI-width decisions can be made (§8.12). `credits` sets flow control (§12).\n3. **Environment hints.** Tern sets `TERM_PROGRAM=tern` and `TERM_PROGRAM_VERSION` in `child_env` (`lib/term/src/pty.rs`, from `Config::term_program`) for every pane: in-window, in the session daemon, and in a daemon reached through `tern remote serve`, which all spawn with `profile::config`. omp has `tern` in `TerminalId` (`packages/tui/src/terminal-capabilities.ts`) for capability flags, and the variable enables the optimistic start (item 1). The **handshake is authoritative**: the environment doesn\'t survive ssh, the query does.\n4. **Opt-outs.** omp: `PI_TUI_NATIVE=0` (and `=1` to force the probe on an unknown terminal). Tern: a "Native program surfaces" setting; when off, Tern never answers `hello`. Inside tmux, screen or zellij (`classifyTerminalMultiplexer`), omp doesn\'t probe, because they swallow APC.',
   '## 4. Surfaces',
   'A **surface** is a program-owned document shown in a pane. A pane can hold any number of *closed* surfaces in its scrollback, but at most one *live* inline surface and one *live* screen surface per screen buffer.',
   'Everything in a live surface is editable at any time, including parts that scrolled up into history. Scrollback is part of the document, not a sealed record of past rows.',
   '### 4.1 Open, close, suspend',
   '```json\n// tsp;o\n{"id":"s1","mode":"inline","title":"omp","role":"omp.session"}\n```',
   '- `mode:"inline"` anchors the surface at the cursor row in the main screen. It flows with scrollback, which is how omp runs today. `mode:"screen"` fills the pane like the alternate screen and is used for omp\'s full-screen apps (`src/apps/*`, full-screen overlays). It is discarded on close whatever `keep` says, never kept.\n- **Role.** `o`\'s `role` names the surface and is exposed on its three region elements as `[data-surface]`, so sheets style a screen by what it is: omp\'s session is `omp.session`, and its esc-esc rewind page is a screen surface with role `omp.rewind` (the replayed transcript, which the chat styles keep on their transcript measure instead of spanning the pane like other screens).\n- **Screen over inline.** A program that doesn\'t use the alternate screen (omp in native mode) shows a full-screen view by opening a screen surface while its inline surface is live. The screen surface *covers* the pane: the grid rows and the inline surface\'s `main`, `dock` and overlays are hidden, and pointer input, the caret and view events (`resize`, `visible`) go to the screen surface. It never closes or changes the inline surface. The inline document, `dock`, `layer`, focus and frame sequence stay as they were, and frames addressed to the inline surface are still applied (the program usually sends none while covered). When the screen surface closes, the inline surface shows again exactly as it was and takes the caret and events back. Nothing has to be resent.\n- **Replacement.** A buffer holds at most one live surface of each mode. A new `o` replaces the buffer\'s live surface of the same mode: an inline one is closed as if `keep:true`, a screen one is discarded. A new inline `o` (a program starting its session) also discards any screen surface still covering the buffer. A screen `o` never touches the inline surface.\n- `x` with `{"id":"s1","keep":true}` closes the surface: the live-only regions (§4.3 `dock`, overlays, focus) are removed and the `main` document stays in scrollback until the shell\'s next prompt (**Back at the prompt**). `keep:false` removes it.\n- **Adopt.** `o` with `{"id":"s1","adopt":true}` reopens a closed surface that is still in this pane\'s scrollback: the same document, fully editable again, with a fresh `dock`. omp adopts after a stop/start cycle (external editor) so the transcript continues in place instead of printing a second copy. If the id isn\'t in the pane (evicted, or another pane), the reply event is `{"ev":"gone","ids":["s1"]}` and the program opens a new surface.\n- `["suspend"]` / `["resume"]` frame ops hand the pane back to the grid temporarily, for example for `!`-interactive bash or an external `$EDITOR`. A suspended surface keeps its place and stops receiving pointer focus. Grid output then appears below it.\n- **Crash safety.** Every live surface of the pane is closed automatically on RIS (`ESC c`) and when the pane\'s process exits: inline ones as if `keep:true` (a dead pane stays to be read), screen ones discarded. The program is then known to be gone, and the terminal sends nothing more until something asks (`q`) or opens a surface (`o`) (§11.3).\n- **Back at the prompt.** OSC 133;A (the shell printed a prompt, so the program is gone) discards every program surface of the pane, including the ones the program already closed with `keep:true` (the terminal\'s own `mode:"block"` command-lens surfaces stay: they are command output, `COMMAND_LENSES.md` §4): like leaving the alternate screen, quitting omp takes its transcript off the pane and the shell\'s rows show as they were, plus the anchor row left blank. `keep:true` therefore only lasts while the program still owns the pane without a prompt in between (an external editor, a stop/start cycle). After a job-control suspend (`^Z`, `fg`) the `adopt` hears `gone` and the program opens a fresh surface. The "no answers" rule of crash safety applies here too.\n- **Leaving.** A program closes its surfaces (`x`) *before* it stops reading input, then drains its input briefly, so replies and events already in flight never reach the next reader of the pty. That reader is usually the shell, which takes them as typed text: zsh reads `ESC _` as insert-last-word and types the previous command\'s last word, then the event\'s JSON. A program never prints or echoes TSP input it receives.\n- **Clean pane.** A live inline surface owns the pane like the alternate screen: the shell\'s rows, the command that started the program, the scrollback and older closed surfaces are not drawn, and nothing scrolls above the surface\'s first row (`Screen::owning_anchor`). They come back when the surface closes or suspends.\n- **Title.** The tab and pane header show the title the program sets (OSC 0/2). When a command opens its first surface, Tern drops the title the shell gave it (zsh\'s preexec title is the command line), so the `o` `title` names the pane until the program sets its own; omp therefore writes its title only after the `o`. Later surfaces of the same command (an adopt after a stop/start cycle) leave the program\'s title alone (`Session::poll`, `Pane::surfaced`).\n- **Stray output.** Bytes that aren\'t TSP while a surface is live (a plugin\'s `console.log`, stderr) go to the grid as usual, but stay hidden with the rest of the grid while the surface owns the pane. They show again once it closes or suspends.\n- **Alternate screen.** A program that switches to the alternate screen (e.g. `vim` launched by omp) covers the pane as usual. Inline surfaces belong to the main screen and come back when it ends.',
   '### 4.2 Anchoring in the grid',
   'The screen gains one per-row field: `Line.surface: Option<SurfaceId>` (`lib/term/src/cell.rs:415`, today `{cells, wrapped, prompt}`). `o` with `mode:"inline"` writes an **anchor line**: zero cells, `wrapped:false`, `surface:Some(id)`. The cursor moves to the next row. The anchor:',
   '- is the only grid row a surface occupies, so a surface\'s size never enters the row arithmetic: nodes deep in scrollback can grow, shrink, appear or vanish without moving, inserting or rewrapping a single grid row;\n- never joins a logical line in `reflow` (`lib/term/src/reflow.rs:78`) and is never trimmed as blank by `push_history` (`screen/history.rs:148`);\n- scrolls into history like any line; when it is evicted past `history_cap`, the surface document is dropped with it;\n- is carried by `snapshot`/`history_snapshot` (`screen/snapshot.rs`) together with its document (§14).',
   'termview draws the pane as **segments**: runs of grid rows with fixed row height, separated by surface blocks at their natural pixel height. Row → y mapping adds the heights of the blocks above. Everything that converts between pixels and cells (selection, mouse reporting, `url_at`, find highlights, the cursor) goes through that mapping. termview already positions absolutely placed DOM at cell coordinates (`.tv-cursor`, `.tv-input`, `lib/termview/src/lib.rs` `draw`), so a surface block is a DOM subtree in the same stacking scheme (`z-index` 1, below the cursor).',
   '**Scroll anchoring.** When content changes height above what the user is looking at (a collapsed card expands in scrollback, a past entry is replaced), the view stays anchored to the content under the viewport. Nothing jumps. Inside a surface block the scroll position is not px into the block but a child of `main` and how far into it (termview\'s `Ruler` and `Spot`, published by the view after every sync and fit): children above it changing height carry it along, and its own child scales it while that child\'s height is an estimate or the child rewraps at a new width, else keeps the px into it (text streaming in below it). While tail-locked (following the live end), the tail stays pinned instead. Ops on nodes outside the viewport are applied immediately to the document. Layout of those nodes is lazy: a cheap height estimate updates the scroll extent now, and exact layout runs when they come into view, correcting the estimate under the same anchoring rule; the view\'s window follows the viewport by the same spot while it measures, so it never unmounts what the viewport is on.',
   'The anchor follows the child\'s identity across inserts, deletions and moves\nbefore it, not its previous index. If that child is removed, the former\nslot is used when available, otherwise the end of the remaining content.',
   'The view follows its block wherever the block\'s anchor row goes: output\nscrolling the screen below it (at the live end or into a full scrollback)\nmoves the block\'s row, not what the view shows. A pane out of sight (a tab\nnot shown, drawn only for its thumbnails) measures nothing and keeps its\nanchor, so it shows the same content when it comes back, whatever arrived\nmeanwhile.',
   '**Transcript windowing.** Spacer extents use the active stylesheet\'s resolved gap and padding, measured block margins, and fold-head heights; hidden blocks contribute no space. Width, font or chat-style changes invalidate old measurements. Replacing mounted blocks with spacers must preserve the transcript\'s extent, so an unchanged tail settles without repeatedly remounting and decoding images.',
   '### 4.3 Regions',
   'A surface\'s root has three optional children with fixed ids:',
   '- `main`: the flowing document (omp\'s transcript). It scrolls with the pane.\n- `dock`: sticky at the pane\'s bottom edge while the surface is live (omp\'s editor, status line, HUDs, working indicator). It is removed on close. The pane\'s scroll view lays out `main` above it and keeps the tail visible (tail-lock) until the user scrolls up; a plain Return in an editor in `dock` (omp sending a prompt) tail-locks it again.\n- `layer`: overlays (§8.7), floating above everything and removed on close.',
   'A screen surface\'s regions share the cover: `main` takes its height and scrolls itself (a `reveal` scrolls it, not the pane, and keeps the node there while the blocks above it settle to their heights, until the user scrolls), and its `dock` sits under `main` (omp\'s rewind bar).',
   '**Aside** (feature `aside`). A `prefs` node in an inline surface\'s `layer` is a sheet docked at the pane\'s right edge, not an overlay: the pane reserves the width of the terminal\'s own settings sheet for it (Tern: the width the user dragged its Settings sheet to, 440 px by default; at most 60 % of the pane), the grid rows, `main` and `dock` end beside it, and the program gets the narrower `cols` in a `resize`. The transcript stays live and scrollable next to the sheet; keys still go wherever the program\'s `focus` says, and a click moves them (`focus` event, §11.3): into the composer beside the sheet, and back to the sheet with a click in it. Closing the node (or the surface) gives the width back. omp\'s `/settings` opens this way when the terminal advertises `aside`, and as a screen surface\'s `main` (a full page over the pane) otherwise.',
   '## 5. Document model',
   'A document is a tree of nodes: `{"id": string, "k": kind, "p": props, "c": [children]}`.',
   '- Ids are program-chosen, unique within the surface, and short (omp uses a base-36 counter). They stay stable for a component\'s lifetime so Tern keeps DOM, highlight state and collapse state across updates.\n- Props are kind-specific (§8), plus common props every node accepts (§6).\n- Text lives in props (`text`, `spans`) or in `md`/`code`/`ansi` bodies. Nothing inherits font metrics from the program.',
   '### 5.1 Frame ops',
   'A frame is `{"sf": surface, "s": seq, "ops": [op…]}`, applied atomically: Tern renders the document only between frames, which replaces DEC 2026 synchronized output for surfaces. `s` increases monotonically per surface. Events that concern one surface carry its id in `sf` too.',
];

/**
 * The turn the fake model streams: a reply per tool call, thinking and saying what `SPEC` says
 * next, then an answer of the rest.
 */
function turn(): Reply[] {
   let next = 0;
   /** The next whole blocks, up to about `max` characters. */
   const take = (max: number) => {
      const out: string[] = [];
      for (let size = 0; size < max && next < SPEC.length; next++) {
         const text = SPEC[next] ?? '';
         out.push(text);
         size += text.length;
      }
      return out.join('\n\n');
   };
   const replies: Reply[] = TOOLS.map(tool => ({ thinking: trim(take(THINKING), THINKING), text: take(TEXT), tools: [tool] }));
   replies.push({ text: take(ANSWER) });
   return replies;
}

/** Bytes omp wrote to the terminal (`out`) and read from it (`in`). */
interface Bytes {
   out: number;
   in: number;
}

/**
 * script(1)'s `-r` recording at `path` (records of a 24-byte header, little-endian: length,
 * seconds, microseconds, direction; then the bytes): the bytes each way between consecutive
 * `edges` (epoch ms), and the TSP frames omp sent in all.
 */
function stdio(path: string, edges: number[]) {
   const data = readFileSync(path);
   const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
   const phases: Bytes[] = edges.slice(1).map(() => ({ out: 0, in: 0 }));
   const written: Buffer[] = [];
   for (let at = 0; at + 24 <= data.length; ) {
      const length = Number(view.getBigUint64(at, true));
      const ms = Number(view.getBigUint64(at + 8, true)) * 1000 + view.getUint32(at + 16, true) / 1000;
      const direction = String.fromCharCode(view.getUint32(at + 20, true));
      if (direction === 'o') written.push(data.subarray(at + 24, at + 24 + length));
      at += 24 + length;
      const phase = phases[edges.findLastIndex(edge => edge <= ms)];
      if (phase && direction === 'o') phase.out += length;
      if (phase && direction === 'i') phase.in += length;
   }
   const frames = Buffer.concat(written).toString('latin1').split('\x1b_tsp;f;').length - 1;
   return { phases, frames };
}

/** One phase of an omp run: the terminal's CPU and GPU seconds (CPU per role too), omp's CPU. */
interface Phase {
   seconds: number;
   cpu: { terminal: number; omp: number; roles: Record<string, number> };
   gpu: number;
   bytes: Bytes;
}

type PhaseName = 'startup' | 'turn';
const PHASES: PhaseName[] = ['startup', 'turn'];

interface OmpRun extends Record<PhaseName, Phase> {
   /** TSP frames omp sent. */
   frames: number;
}

/** A phase's medians over an app's runs. */
interface OmpMedians {
   seconds: number;
   terminal: number;
   gpu: number;
   omp: number;
   out: number;
   in: number;
}

/** Runs omp's turn once in `config`'s app and renderer. */
async function ompOnce(config: string, placement: Placement, replies: Reply[], omp: string): Promise<OmpRun> {
   const target = OMP[config];
   if (!target) throw new Error(`no omp config ${config}`);
   const { app, env } = target;
   const dir = scratch();
   const home = join(dir, 'home');
   ompHome(home);
   const model = new Model({ [PROMPT]: replies }, 'Surface frames', join(dir, 'requests.jsonl'));
   model.install(home);
   try {
      const term = await launch(app, dir, placement);
      await settle(term.pids);
      const record = join(dir, 'stdio.rec');
      const pidFile = join(dir, 'omp.pid');
      const assignments = Object.entries({ ...paneEnv(home), ...env }).map(([key, value]) => `${key}=${value}`);
      const command = ['env', ...assignments, omp, '--model', 'demo/demo', '--no-lsp', '--no-extensions', PROMPT].map(quote).join(' ');
      // omp under script(1): `-r` records every byte each way with its time, `-F` as it goes.
      const script = `exec script -q -r -F ${quote(record)} /bin/sh -c ${quote(`echo $$ > ${quote(pidFile)} && exec ${command}`)}`;
      writeFileSync(join(dir, 'omp.sh'), `cd ${quote(ROOT)}\n${script}\n`);
      const launched = await sample(term.pids);
      const exited = term.send('run', join(dir, 'omp.sh'), 900_000);
      const pid = await until(
         () => {
            const text = existsSync(pidFile) ? readFileSync(pidFile, 'utf8').trim() : '';
            return text ? Number(text) : undefined;
         },
         30_000,
         'omp never started',
         POLL_MS,
      );
      const pids = { ...term.pids, omp: pid };
      await until(() => model.firstRequest, 120_000, 'omp never asked the model', POLL_MS);
      const asked = await sample(pids);
      await model.finished(PROMPT, 600_000);
      await Bun.sleep(TAIL_MS);
      const done = await sample(pids);
      kill(pid, 'SIGTERM');
      if (!(await Promise.race([exited.then(() => true), Bun.sleep(15_000).then(() => false)]))) kill(pid, 'SIGKILL');
      const { phases, frames } = stdio(record, [launched, asked, done].map(({ at }) => performance.timeOrigin + at));
      if ((config === 'tern-tsp') !== frames > 0) throw new Error(`${config}: omp sent ${frames} TSP frames`);
      const roles = Object.keys(term.pids);
      const phase = (from: Sample, to: Sample, bytes: Bytes = { out: 0, in: 0 }): Phase => {
         const terminal = spent(from.cpu, to.cpu, roles);
         return {
            seconds: (to.at - from.at) / 1000,
            cpu: { terminal: terminal.total, omp: (to.cpu.omp ?? 0) - (from.cpu.omp ?? 0), roles: terminal.each },
            gpu: spent(from.gpu, to.gpu, roles).total,
            bytes,
         };
      };
      return { startup: phase(launched, asked, phases[0]), turn: phase(asked, done, phases[1]), frames };
   } finally {
      for (const term of open) await term.close();
      model.stop();
      rmSync(dir, { recursive: true, force: true });
   }
}

async function ompTurns() {
   const runs = integer('--runs', '3', 1);
   const omp = Bun.which('omp');
   if (!omp) throw new Error('no omp on PATH');
   const replies = turn();
   const placement = await calibrate();
   const about = await setup(placement);
   const version = Bun.spawnSync([omp, '--version']).stdout.toString().trim();
   console.error(`omp: ${version}, ${replies.length} replies, ${runs} runs per app; grid ${placement.grid} (rows cols), ${about.machine}`);
   const configs = Object.keys(OMP).filter(config => APPS.includes(OMP[config]?.app ?? 'tern'));
   const samples: Record<string, OmpRun[]> = {};
   for (let run = 0; run < runs; run++) {
      // The apps take turns going first.
      for (const config of [...configs.slice(run % configs.length), ...configs.slice(0, run % configs.length)]) {
         const measured = await ompOnce(config, placement, replies, omp);
         (samples[config] ??= []).push(measured);
         const { turn: t } = measured;
         console.error(`${config} run ${run + 1}/${runs}: turn ${t.seconds.toFixed(1)} s, terminal CPU ${t.cpu.terminal.toFixed(3)} s, omp CPU ${t.cpu.omp.toFixed(3)} s, ${(t.bytes.out / 1024).toFixed(1)} KiB out`);
      }
   }

   const medians: Record<string, Record<string, OmpMedians>> = {};
   const kib = (bytes: number) => (bytes / 1024).toFixed(1);
   console.log(['phase', 'app', 's', 'terminal CPU s', 'terminal GPU ms', 'omp CPU s', 'CPU s', 'omp→terminal KiB', 'terminal→omp KiB'].join('\t'));
   for (const phase of PHASES) {
      const mediansOf: Record<string, OmpMedians> = {};
      medians[phase] = mediansOf;
      for (const config of configs) {
         const of = (pick: (run: Phase) => number) => median((samples[config] ?? []).map(run => pick(run[phase])));
         const m: OmpMedians = {
            seconds: of(run => run.seconds),
            terminal: of(run => run.cpu.terminal),
            gpu: of(run => run.gpu),
            omp: of(run => run.cpu.omp),
            out: of(run => run.bytes.out),
            in: of(run => run.bytes.in),
         };
         mediansOf[config] = m;
         const cpu = of(run => run.cpu.terminal + run.cpu.omp);
         console.log([phase, config, m.seconds.toFixed(1), m.terminal.toFixed(3), (m.gpu * 1000).toFixed(1), m.omp.toFixed(3), cpu.toFixed(3), kib(m.out), kib(m.in)].join('\t'));
      }
   }
   write('omp', { scenario: 'omp', ...about, omp: { path: omp, version }, prompt: PROMPT, replies, runs, medians, samples });
}

try {
   if (others.includes('iterm2')) takeIterm();
   await (scenario === 'stream' ? stream() : ompTurns());
} finally {
   for (const term of open) term.kill();
   restoreIterm();
   sweep();
}
