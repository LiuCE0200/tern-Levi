-- Each take starts with a copy of sterna, at the same point in its history as the last take ended.
local h = film.host
local G = film.include('grid.lua')
local S = {}

local base = '/tmp/tern-showcase'
S.SCRATCH_DIR = base .. '/' .. h.hash(h.read(film.root .. '/story.lua'))
S.SOURCES = S.SCRATCH_DIR .. '/src'
S.BIN = S.SCRATCH_DIR .. '/bin'
local runs = S.SCRATCH_DIR .. '/runs'

S.FIX = {
   '    // Between the two fixes, where the latitude is zero.',
   '    Some(a.day + (b.day - a.day) * a.lat / (a.lat - b.lat))',
}
S.FIX_SUBJECT = 'Interpolate the equator crossing'
-- A minute before the headless clock's noon, also used by takes that make the commit themselves.
S.FIX_DATE = '2026-09-27T11:59:00Z'

local function crossing(body)
   return string.format([=[//! Where a track crosses the equator.

use crate::track::Fix;

/// The day a track first crosses the equator.
pub fn equator(track: &[Fix]) -> Option<f32> {
    let [a, b] = track.array_windows().find(|[a, b]| a.lat * b.lat < 0.0)?;
%s
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORTH: Fix = Fix { day: 58.0, lat: 2.4, lon: -27.9 };
    const SOUTH: Fix = Fix { day: 60.0, lat: -1.6, lon: -27.1 };

    #[test]
    fn equator_is_interpolated() {
        assert_eq!(equator(&[NORTH, SOUTH]), Some(59.2));
    }

    #[test]
    fn staying_north_never_crosses() {
        assert_eq!(equator(&[NORTH, NORTH]), None);
    }
}
]=], body)
end

local track = [=[//! A tag's fixes, as its geolocator logged them.

/// Where a tern was at noon on one day of its year.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    /// Days since the bird left the colony.
    pub day: f32,
    /// Degrees north of the equator.
    pub lat: f32,
    /// Degrees east of Greenwich.
    pub lon: f32,
}

/// Reads `day,lat,lon` rows; the header and any row that doesn't parse are skipped.
pub fn read(csv: &str) -> Vec<Fix> {
    csv.lines().filter_map(row).collect()
}

fn row(line: &str) -> Option<Fix> {
    let mut cells = line.split(',').map(|cell| cell.trim().parse::<f32>().ok());
    Some(Fix { day: cells.next()??, lat: cells.next()??, lon: cells.next()?? })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rows() {
        assert_eq!(read("58,2.4,-27.9"), [Fix { day: 58.0, lat: 2.4, lon: -27.9 }]);
    }

    #[test]
    fn skips_the_header() {
        assert_eq!(read("day,lat,lon\n0,70.5,-22.0").len(), 1);
    }
}
]=]

local legs = [=[//! The legs of a year: south to the ice, then north to the colony.

use crate::track::Fix;

/// Splits a track where the bird turns for home: at its southernmost fix.
pub fn split(track: &[Fix]) -> (&[Fix], &[Fix]) {
    let turn = track.iter().enumerate().min_by(|a, b| a.1.lat.total_cmp(&b.1.lat)).map_or(0, |(at, _)| at);
    track.split_at(turn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: f32, lat: f32) -> Fix {
        Fix { day, lat, lon: -30.0 }
    }

    #[test]
    fn splits_at_the_southernmost_fix() {
        let track = [at(0.0, 70.0), at(90.0, -71.0), at(300.0, 69.0)];
        assert_eq!(split(&track).0.len(), 1);
    }

    #[test]
    fn an_empty_track_has_no_legs() {
        assert_eq!(split(&[]), (&[][..], &[][..]));
    }
}
]=]

-- Tag 4172's year: Greenland to the Weddell Sea and back, crossing between days 58 and 60.
local route = {
   {0, 70.5, -22}, {14, 61, -31}, {30, 46, -36}, {44, 21, -24},
   {58, 2.4, -27.9}, {60, -1.6, -27.1}, {78, -34, -8}, {100, -66, -24},
   {150, -70, -42}, {206, -67, -30}, {228, -38, -26}, {246, -4, -34},
   {262, 28, -44}, {284, 56, -38}, {300, 70.2, -22.4}, {330, 70.6, -21.8},
}

local csv
function S.tracks()
   if csv then return csv end
   local rows = {'day,lat,lon'}
   local turn = 2
   for day = 0, 330, 2 do
      while route[turn][1] < day do turn += 1 end
      local a, b = route[turn - 1], route[turn]
      local t = (day - a[1]) / (b[1] - a[1])
      -- The same scatter every run, none at the route's own turns.
      local scatter = if t == 0 or t == 1 then 0 else math.sin(day * 12.9898) * 0.6
      local lat = a[2] + (b[2] - a[2]) * t + scatter
      local lon = a[3] + (b[3] - a[3]) * t + scatter * 0.7
      table.insert(rows, string.format('%d,%.1f,%.1f', day, lat, lon))
   end
   csv = table.concat(rows, '\n') .. '\n'
   return csv
end

S.CARD = 'Equator crossing lands a day late'
S.BOARD = [=[# sterna

## Backlog

- [ ] Draw both legs on a globe #map
- [ ] Read light-level files #tags
- [ ] Export a track as GeoJSON #map

## Doing

- [ ] Equator crossing lands a day late #bug
- [ ] Find the wintering grounds #legs

## Done

- [x] Read a tag's fixes from CSV #tags
- [x] Split a year into legs #legs
]=]

local authors = {
   ada = {'Ada Okafor', 'ada@sterna.dev'},
   noor = {'Noor Haddad', 'noor@sterna.dev'},
}

local function commit(dir, subject, author, when)
   local identity = authors[author]
   local date = if type(when) == 'number' then string.format('2026-09-%02dT10:30:00Z', when) else when
   G.git(dir, 'add', '-A')
   h.run({
      'git', '-c', 'user.name=' .. identity[1], '-c', 'user.email=' .. identity[2], '-c', 'commit.gpgsign=false',
      'commit', '-q', '-m', subject, '--date', date,
   }, {
      cwd = dir, clear = true,
      env = {PATH = h.env('PATH') or '', HOME = dir, GIT_COMMITTER_DATE = date},
   })
end

function S.commitFix(dir)
   commit(dir, S.FIX_SUBJECT, 'ada', S.FIX_DATE)
end

local function history(dir)
   h.mkdir(dir)
   G.git(dir, 'init', '-q', '-b', 'main')
   local function put(path, text)
      h.write(dir .. '/' .. path, text)
   end
   local function packageFiles(version)
      local package = 'name = "sterna"\nversion = "' .. version .. '"\n'
      put('Cargo.toml', '[package]\n' .. package .. 'edition = "2024"\n')
      put('Cargo.lock', '# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\n' .. package)
   end
   local function lib(...)
      put('src/lib.rs', '//! Follows tagged Arctic terns from pole to pole.\n\npub mod ' .. table.concat({...}, ';\npub mod ') .. ';\n')
   end

   put('.gitignore', '/target\n')
   packageFiles('0.1.0')
   put('README.md', "# sterna\n\nFollows tagged Arctic terns from pole to pole: reads a geolocator's fixes, splits the year into legs and finds where a track crosses the equator.\n")
   lib('track')
   put('src/track.rs', track)
   commit(dir, "Start sterna: read a tag's fixes", 'ada', 14)

   lib('legs', 'track')
   put('src/legs.rs', legs)
   commit(dir, 'Split a year into legs', 'ada', 16)
   G.git(dir, 'tag', 'v0.1.0')

   G.git(dir, 'checkout', '-q', '-b', 'globe')
   put('docs/globe.md', '# The globe\n')
   commit(dir, 'Sketch the globe', 'noor', 17)
   G.git(dir, 'checkout', '-q', 'main')

   lib('crossing', 'legs', 'track')
   put('src/crossing.rs', crossing('    Some(b.day)'))
   commit(dir, 'Find where a track crosses the equator', 'ada', 19)
   put('data/tracks.csv', S.tracks())
   commit(dir, "Add tag 4172's year", 'noor', 22)
   G.git(dir, 'tag', 'v0.2.0')

   G.git(dir, 'checkout', '-q', 'globe')
   put('docs/globe.md', '# The globe\n\nAn orthographic view centred on the mid-Atlantic, one line per leg.\n')
   commit(dir, 'Centre the globe on the mid-Atlantic', 'noor', 23)
   G.git(dir, 'checkout', '-q', 'main')

   packageFiles('0.3.0')
   put('TODO.md', S.BOARD)
   commit(dir, 'Plan 0.3 on the board', 'ada', 25)
end

S.TESTS = {
   'crossing::tests::equator_is_interpolated',
   'crossing::tests::staying_north_never_crosses',
   'legs::tests::an_empty_track_has_no_legs',
   'legs::tests::splits_at_the_southernmost_fix',
   'track::tests::reads_rows',
   'track::tests::skips_the_header',
}

local compiling = {
   '   Compiling sterna v0.3.0 (/Users/ada/src/sterna)',
   '    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.48s',
   '     Running unittests src/lib.rs (target/debug/deps/sterna-6f0c1d2be4a97a35)',
   '', 'running 6 tests',
}

-- One key for the build, one per test, one for the verdict.
function S.testRun(failing)
   local pieces = {compiling}
   for i, test in ipairs(S.TESTS) do
      local result = if failing and i == 1 then 'FAILED' else 'ok'
      table.insert(pieces, {'test ' .. test .. ' ... ' .. result})
   end
   local failed = if failing then 1 else 0
   local verdict = string.format('test result: %s. %d passed; %d failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s',
      if failing then 'FAILED' else 'ok', #S.TESTS - failed, failed)
   if failing then
      table.insert(pieces, {
         '', 'failures:', '', '---- ' .. S.TESTS[1] .. ' stdout ----', '',
         "thread '" .. S.TESTS[1] .. "' panicked at src/crossing.rs:20:9:",
         'assertion `left == right` failed',
         '  left: Some(60.0)',
         ' right: Some(59.2)',
         'note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace',
         '', '', 'failures:', '    ' .. S.TESTS[1], '', verdict, '', 'error: test failed, to rerun pass `--lib`',
      })
   else
      table.insert(pieces, {'', verdict, ''})
   end
   return pieces
end

local fixed = 'a.lat - b.lat'

-- The shell and the agent print the same pieces, the agent on a tester's clock instead of keys.
local function cargo(building)
   local script = {'#!/bin/sh', "if grep -q '" .. fixed .. "' src/crossing.rs; then"}
   local function run(color, failing)
      for i, piece in ipairs(S.testRun(failing)) do
         local text = table.concat(piece, '\n') .. '\n'
         h.write(building .. '/runs/' .. color .. '/' .. (i - 1) .. '.txt', text)
         table.insert(script, "cat <<'EOF'\n" .. text .. 'EOF')
         table.insert(script, if i == 1 then 'sleep 0.5' else 'sleep 0.12')
      end
   end
   run('green', false)
   table.insert(script, 'else')
   run('red', true)
   table.insert(script, 'exit 101\nfi\n')
   local bin = building .. '/bin/cargo'
   h.write(bin, table.concat(script, '\n'))
   h.executable(bin)
end

-- Publish the whole version at once. A concurrent builder's private tree is reaped at exit.
function S.props()
   if h.exists(S.SCRATCH_DIR) then return end
   h.mkdir(base)
   local building = h.temp('building-', base)
   local src = building .. '/src'
   local broken = src .. '/broken/sterna'
   history(broken)
   h.run({'cp', '-R', src .. '/broken', src .. '/fixed'})
   h.write(src .. '/fixed/sterna/src/crossing.rs', crossing(table.concat(S.FIX, '\n')))
   h.run({'cp', '-R', src .. '/fixed', src .. '/committed'})
   S.commitFix(src .. '/committed/sterna')
   cargo(building)
   local ok, err = pcall(h.move, building, S.SCRATCH_DIR)
   if not ok and not h.exists(S.SCRATCH_DIR) then error(err) end
end

-- The recorder owns a fresh private HOME, possibly on a different volume.
function S.sterna(dir, stage)
   S.props()
   assert(not h.exists(dir), 'refusing to overwrite an existing checkout: ' .. dir)
   h.mkdir(assert(dir:match('^(.+)/[^/]+$')))
   h.run({'cp', '-R', S.SOURCES .. '/' .. stage .. '/sterna', dir})
end

function S.shown(piece)
   for i = #piece, 1, -1 do
      local last = string.match(piece[i], '^%s*(.-)%s*$')
      if last ~= '' then
         local words = string.split(last, ' ')
         return 'plugins expect ' .. G.quote(table.concat(words, ' ', 1, math.min(3, #words)))
      end
   end
   return 'plugins expect ""'
end

function S.tested(failing)
   local commands = {'type "cargo test"', 'key Enter'}
   for _, piece in ipairs(S.testRun(failing)) do
      table.insert(commands, 'type "."')
      table.insert(commands, S.shown(piece))
   end
   table.insert(commands, 'type "."')
   table.insert(commands, 'ready')
   table.insert(commands, 'git-read')
   return commands
end

S.LIST_TESTS = 'click ".sf-block .sf-section-head"'
S.DESK = {1040, 660}

function S.shell()
   return 'cd ~/src/sterna && cargo() { local run=' .. runs .. '/red piece key; '
      .. "grep -q '" .. fixed .. "' src/crossing.rs && run=" .. runs .. '/green; '
      .. 'for piece in $run/*.txt; do read -rsk1 key; cat $piece; done; read -rsk1 key; '
      .. '[[ $run == *green ]] || return 101; } && clear'
end

function S.fromFixtures(file)
   return '../../src/sterna/' .. file
end

function S.checkout(stage)
   return 'cp -R ' .. S.SOURCES .. '/' .. stage .. '/. ~/src && ' .. S.shell()
end

function S.desk(stage)
   return {
      'decorations lights', 'theme dark "anthracite"', 'ui-font-size 14', 'font 17', 'ready',
      'prefs terminal', 'click ".tn-ps-o[data-style=pastel]"', 'prefs close',
      'run ' .. G.quote(S.checkout(stage)), 'ready', 'git-read',
   }
end

return S
