-- Shared blocking for the Tern films. Camera, lift and cue keys are film beats;
-- start is the take's beat at the cut. Each recipe returns fresh shot data.
local WHIP, SWING, POPOVER = 620, 0.5, 34
local AGENT, LANDED, GREEN = 8, 11.75, 40
local D = {WHIP = WHIP, SWING = SWING, POPOVER = POPOVER}
D.ROOT = assert(film.root:match('^(.*)/lib/film/examples/launch%-video$'), 'expected the launch-video example in a Tern checkout')
D.OUT = D.ROOT .. '/target/showcase'

-- Inspect a single take on its own clock, flat, optionally through a CSS-pixel crop.
function D.preview(fixtures, lifts)
   local name = fixtures.preview
   local take = fixtures.takes[name]
   local x, y, w, h = unpack(fixtures.crop or {0, 0, take.width, take.height})
   -- Keep both dimensions even after the draft downsample.
   local height = 4 * math.floor(480 * h / w + 0.5)
   local shot = {
      take = name, from = 0, to = take.duration, start = 0, lifts = lifts,
      camera = {{beat = 0, look = {x + w / 2, y + h / 2}, zoom = 1080 / h,
         pitch = 0, yaw = 0, aperture = 0, ambient = 1}},
   }
   return {bpm = fixtures.bpm, fps = fixtures.fps, width = 1920, height = height,
      style = 'flat', takes = fixtures.takes, shots = {shot}, silent = true}
end

-- Leave on a beat and arrive `over` beats later. Even at rest the lens creeps in,
-- at most six beats. An explicit `beat` key arrives without this lead-in.
local function travelled(first, ...)
   local keys = {first}
   local zoom, since = first.zoom, first.beat
   local function arrive(key)
      if key.on then
         local on = key.on
         if on > since then
            zoom = zoom * (1 + 0.012 * math.min(on - since, 6))
            table.insert(keys, {beat = on, zoom = zoom, ease = 'linear'})
         end
         key.beat, key.ease = on + (key.over or 0.7), key.ease or 'out'
         key.on, key.over = nil, nil
      end
      table.insert(keys, key)
      zoom, since = key.zoom or zoom, key.beat
   end
   -- A run of alternate coverage can sit between two shared moves.
   for _, move in ipairs({...}) do
      if move[1] then
         for _, key in ipairs(move) do arrive(key) end
      else
         arrive(move)
      end
   end
   return keys
end

-- A slab leans away, nearer on the left or on the right.
local function left(key)
   key.pitch, key.yaw = 38, -16
   return key
end
local function right(key)
   key.pitch, key.yaw = 38, 14
   return key
end
D.travelled, D.left, D.right = travelled, left, right

-- The TUI's mark, name, status and input are terminal cells. They cross into the
-- welcome lockup and the two halves of the composer, chips below the text.
function D.opening(split)
   local tui = {
      mark = {347, 73, 126.2, 101.2}, name = {515.5, 73, 157.3, 101.2},
      status = {9, 273.5, 1017, 24.5}, input = {9, 298, 1017, 20},
   }
   local view = {name = {511, 127, 90, 49}, text = {123.7, 271.5, 792.6, 97}, chips = {123.7, 368.5, 792.6, 51.6}}
   -- The status passes over the input on its way under it.
   local status = {{5, 0}, {5.75, 46}, {8.75, 46}, {9.5, 96, 'inout'}, {10.3, 40, 'inout'}, {10.8, 0, 'in'}}
   local input = {{5.5, 0}, {6.25, 30}, {10.2, 30}, {10.7, 0, 'in'}}
   if split then
      status[3] = split.status
      table.insert(input, 3, split.input)
   end
   return {
      take = 'tui', from = 0, to = LANDED, start = 0,
      over = {take = 'agent', start = -AGENT, mix = {{AGENT, 0}, {AGENT + 0.5, 1}}},
      camera = travelled(
         {beat = 0, look = {510, 206}, zoom = 3.4, pitch = 0, yaw = 0, aperture = 14},
         {beat = 2, look = {510, 198}, zoom = 3.65, ease = 'linear'},
         {on = 2, over = 0.9, look = {250, 296}, zoom = 3.7},
         left{on = 4, over = 2.2, look = {520, 200, 40}, zoom = 2.3, dim = 0.75},
         {on = AGENT, over = 2.4, look = {520, 270, 50}, zoom = 2.15, dim = 0.8},
         {beat = LANDED, look = {520, 150, 0}, zoom = 3.6, dim = 1}
      ),
      lifts = {
         {box = tui.mark, radius = 6, height = {{4, 0}, {4.75, 80}, {11.3, 80}, {LANDED, 0, 'in'}},
            to = {track = 'mark', at = {{10.4, 0}, {11.3, 1}}, radius = 10}},
         {box = tui.name, radius = 6, height = {{4.5, 0}, {5.25, 64}, {11.3, 64}, {LANDED, 0, 'in'}},
            to = {box = view.name, at = {{10.5, 0}, {11.4, 1}}, radius = 6}},
         {box = tui.status, radius = 5, height = status,
            to = {box = view.chips, at = {{8.75, 0}, {10.3, 1}}, radius = 14}},
         {box = tui.input, radius = 5, height = input,
            to = {box = view.text, at = {{8.65, 0}, {10.2, 1}}, radius = 14}},
      },
      cues = {{beat = 0, kind = 'stab'}, {beat = 2, kind = 'stab'}, {beat = AGENT, kind = 'hit'}},
   }
end

-- A swipe a beat, back to omp just before the first key. The second run counts
-- its tests in, a tick each, up to the chime.
function D.agent(transcript, edit)
   local reel = {takes = {'agent', 'antigravity', 'claude', 'codex', 'agent'}, turn = {}, slide = 110}
   local ticks = {}
   for i = 0, 3 do
      table.insert(reel.turn, {12 + i, i})
      table.insert(reel.turn, {12.6 + i, i + 1, 'out'})
      table.insert(ticks, {beat = 12 + i, kind = 'tick', gain = -3, pan = -0.3 + i * 0.2})
   end
   for i = 0, 5 do
      table.insert(ticks, {beat = 33 + i / 2, kind = 'tick', gain = -6 + i, pan = -0.4 + i * 0.16})
   end
   table.insert(ticks, {beat = GREEN - 0.25, kind = 'whip'})
   return {
      take = 'agent', from = LANDED, to = GREEN, start = LANDED - AGENT,
      camera = travelled(
         left{beat = LANDED, look = {520, 150}, zoom = 3.6, aperture = 14},
         {on = 16, over = 0.8, look = {340, 318}, zoom = 3.3},
         {beat = 19.9, look = {380, 322}, zoom = 3.5, ease = 'linear'},
         transcript,
         {on = 32, over = 0.75, look = {380, 400, 0}, zoom = 2.4, dim = 1},
         {beat = 35.9, look = {380, 330}, zoom = 2.6, ease = 'linear'},
         {on = 36, over = 0.6, look = {400, 330}, zoom = 2.8},
         {on = 37, over = 1, look = {396, 440}, zoom = 2.6, ease = 'inout'},
         {on = GREEN - SWING, over = SWING, look = {396 + WHIP, 440}, ease = 'in'}
      ),
      lifts = {
         {box = {180, 112, 680, 115}, radius = 0, quiet = true, reel = reel,
            height = {{LANDED, 0.05}, {16, 0.05}, {16.01, 0, 'linear'}}},
         edit,
      },
      cues = ticks,
   }
end

-- The user's own check. The command keeps its rhythm even in a shorter cut.
function D.green(to, pan, ...)
   return {
      take = 'green', from = GREEN, to = to, start = 0,
      camera = travelled(
         right{beat = GREEN, look = {116 - WHIP, 70}, zoom = 5.2, aperture = 14},
         {beat = GREEN + SWING, look = {116, 70}, ease = 'out'},
         {beat = 43.9, look = {132, 78}, zoom = 4.6, ease = 'linear'},
         {on = 44, over = pan, look = {300, 150}, zoom = 2.9}, ...
      ),
   }
end

-- Push off the test list into search, then descend through the hits.
function D.search(ready, ...)
   local at = ready.beat
   return travelled(
      right(ready),
      {on = at, over = 0.75, look = {400, 94, POPOVER}, zoom = 3.3, aperture = 14},
      {beat = at + 2.9, look = {420, 96, POPOVER}, zoom = 3.5, ease = 'linear'},
      {on = at + 3, over = 0.5, look = {520, 232, POPOVER}, zoom = 2.3}, ...
   )
end

-- Find the track, open it as a table, plot a year and read the crossing off it.
function D.verify(at)
   local stop = at + 8
   return {
      take = 'verify', from = at, to = stop, start = 0,
      camera = travelled(
         left{beat = at, look = {470 - WHIP, 130, POPOVER}, zoom = 2.5, aperture = 14},
         {beat = at + SWING, look = {470, 130, POPOVER}, ease = 'out'},
         {beat = at + 1.95, look = {470, 215, POPOVER}, zoom = 3.0},
         {on = at + 2, over = 0.6, look = {200, 300, 0}, zoom = 2.7},
         {on = at + 4, over = 0.75, look = {700, 315}, zoom = 2.3},
         {on = at + 6, over = 0.75, look = {640, 290}, zoom = 2.9},
         {on = stop - SWING, over = SWING, look = {640 + WHIP, 290}, ease = 'in'}
      ),
      lifts = {{track = 'palette', radius = 14, quiet = true,
         height = {{at, POPOVER}, {at + 1.95, POPOVER}, {at + 2, 0, 'in'}}}},
      cues = {{beat = stop - 0.25, kind = 'whip'}},
   }
end

-- Lift the bug's card from Doing and land it in Done. Match the next shot or whip out.
function D.board(at, stop, match)
   return {
      take = 'board', from = at, to = stop, start = 0,
      camera = travelled(
         right{beat = at, look = {470 - WHIP, 190}, zoom = 2.9, aperture = 14},
         {beat = at + SWING, look = {470, 190}, ease = 'out'},
         {on = at + 2, look = {470, 165, 110}, zoom = 3.1, dim = 0.7},
         {on = at + 3, over = 0.9, look = {750, 165, 140}, ease = 'inout'},
         {on = at + 4, over = 0.5, look = {768, 172, 0}, dim = 1},
         match or {on = stop - SWING, over = SWING, look = {768 + WHIP, 188}, ease = 'in'}
      ),
      lifts = {{track = 'card', radius = 8, tint = 0.05,
         height = {{at + 2, 0}, {at + 2.75, 110}, {at + 3.4, 150, 'inout'}, {at + 4, 0, 'in'}},
         fly = {{at + 3, 326.3, 133.5}, {at + 3.9, 630, 133.5}, {at + 4, 630, 133.5}}}},
      cues = not match and {{beat = stop - 0.25, kind = 'whip'}} or nil,
   }
end

-- Tab peek walks back three cards; Carly puts the whole story on one tab.
function D.all(at, match)
   local function cardX(n) return 93.2 + 170.7 * (n - 1) end
   local stop = at + 12
   return {
      take = 'all', from = at, to = stop, start = 0,
      camera = travelled(
         right(match or {beat = at, look = {cardX(6) - WHIP, 128}, zoom = 3.3, aperture = 14}),
         {beat = at + (match and 0.8 or 0.6), look = {cardX(6), 128}, zoom = 3.3, ease = 'out'},
         {on = at + 1, over = 0.6, look = {cardX(5), 128}, zoom = 3.4},
         {on = at + 2, over = 0.6, look = {cardX(4), 128}, zoom = 3.46},
         {on = at + 3, over = 0.6, look = {cardX(3), 128}, zoom = 3.52},
         {on = at + 4, look = {790, 88, POPOVER}, zoom = 3.2},
         {beat = at + 6.5, look = {790, 96, POPOVER}, zoom = 3.32, ease = 'linear'},
         {beat = at + 6.8, look = {790, 98, 0}, ease = 'in'},
         {beat = at + 7.9, look = {790, 106}, zoom = 3.4, ease = 'linear'},
         {on = at + 8, over = 0.9, look = {520, 352, 0}, zoom = 1.5},
         {on = stop - SWING, over = SWING, look = {520 + 2 * WHIP, 352}, ease = 'in'}
      ),
      lifts = {{track = 'pill', radius = 26, quiet = true,
         height = {{at + 4, 0}, {at + 4.4, POPOVER, 'out'}, {at + 6.5, POPOVER}, {at + 6.8, 0, 'in'}}}},
      cues = {{beat = at + 8, kind = 'hit'}, {beat = stop - 0.25, kind = 'whip'}},
   }
end

function D.card(first, last, terminals, install, morph)
   return {
      from = first, to = last, title = 'Tern', icon = D.ROOT .. '/app/tern/assets/icon/tern.svg',
      morph = morph, hinge = "don't have to",
      claims = {
         {beat = first + 1, who = 'IDEs', what = 'be slow.'},
         {beat = first + 4, who = 'Agents', what = 'flicker.'},
         {beat = terminals, who = 'Terminals', what = 'be plain.'},
      },
      install = {beat = install, text = 'curl -fsSL https://stencil.so/tern.sh | sh'},
   }
end

return D
