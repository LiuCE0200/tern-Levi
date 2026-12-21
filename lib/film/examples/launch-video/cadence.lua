-- target/debug/tern film --run lib/film/examples/launch-video/film.lua --cadence --prepare
-- target/debug/tern film lib/film/examples/launch-video/cadence.lua --dir .
-- Everything is on the score's 128-beat clock except the second column of
-- media (the local take beat). Overlays run at normal speed through a handoff.
local D = film.include('direction.lua')
local out = D.OUT .. '/cadence/'
local fixtures = film.data or film.read(out .. 'fixtures.json')
local takes = fixtures.takes

-- Frame the hit at the top of the editor in the split, not in the middle
-- of the file header. Zoom gives the line its full width. Return to the top
-- before selecting the two lines that fly into the diff.
if takes.find then
   -- The async search reveal can already have scrolled the split. Start
   -- from the document origin so the offset is absolute on every capture.
   local scroll = {
      {at = 6.01, cmd = 'move 800 520'},
      {at = 6.01, cmd = 'wheel -1040 -660', sync = true},
      {at = 6.01, cmd = 'wait 600', sync = true},
      {at = 6.01, cmd = 'wheel 153 110'},
      {at = 6.01, cmd = 'move 700 620'},
      {at = 6.01, cmd = 'wait 400', sync = true},
      {at = 11.99, cmd = 'wheel 0 -110'},
      {at = 11.99, cmd = 'wait 400', sync = true},
   }
   local events = takes.find.events
   table.move(scroll, 1, #scroll, #events + 1, events)
end
if fixtures.preview then return D.preview(fixtures) end
local travelled, left, right = D.travelled, D.left, D.right
local WHIP, POPOVER = D.WHIP, D.POPOVER

-- The commit subject now runs at twice the speed. Sound every four letters
-- instead of every two so the keyboard still plays sixteenths.
local keys = takes.review.cues
for i = #keys, 1, -1 do
   local cue = keys[i]
   if cue.kind == 'tap' and cue.beat >= 4.5 and cue.beat < 8.5 and cue.beat % 0.5 ~= 0 then
      table.remove(keys, i)
   end
end

local function ready(beat)
   return {beat = beat, look = {497, 193}, zoom = 1.74, ease = 'out', aperture = 6}
end
local green = D.green(48, 0.375,
   {beat = 46, look = {318, 221}, zoom = 2.98, ease = 'linear'},
   ready(46.68)
)
-- Keep the command in real time; compress only the repeated test output.
green.media = {{40, 0}, {44, 4}, {46, 8}, {47, 9}, {47.75, 9.75}, {48, 12}}

-- Keep the framing locked as the two lines cross from the editor into Git.
-- The focus plane follows their arc and stays on the addition through staging.
local function landed()
   return {beat = 60, look = {358, 274}, zoom = 2.34, focus = {361, 345, 0}, dim = 1, aperture = 8, ease = 'in'}
end
local board = D.board(78, 84, {beat = 84, look = {768, 190, 0}, zoom = 3.4, ease = 'linear'})
board.media = {{78, 0}, {82.5, 4.5}, {84, 8}}

local shots = {
   -- Separate the status and input in depth before the native field arrives.
   D.opening{status = {8.75, 73, 'inout'}, input = {8.5, 18, 'inout'}},
   -- Read the explanation, diagram and edit inline. Only the welcome reel lifts.
   D.agent{
      {on = 20, over = 0.8, look = {559, 325}, zoom = 1.82, aperture = 8},
      {beat = 23.95, look = {540, 327}, zoom = 1.86, ease = 'linear'},
      {beat = 24, look = {540, 327}, zoom = 1.86, ease = 'linear', aperture = 14},
      {on = 24, over = 0.6, look = {360, 360}, zoom = 2.9},
      {on = 25.5, over = 0.8, look = {475, 326}, zoom = 2.32, aperture = 6},
      {beat = 32, look = {475, 326}, zoom = 2.32, ease = 'linear'},
   },
   green,
   {
      take = 'find', from = 48, to = 60,
      media = {{48, 0}, {53, 5}, {53.5, 6}, {55, 7.5}, {55.5, 9}, {57, 10.5}, {57.5, 11.5}, {58, 12}, {60, 16}},
      over = {take = 'review', start = -12, mix = {{58.76, 0}, {59.41, 1, 'inout'}}},
      camera = D.search(ready(48),
         {beat = 53.25, look = {500, 300, POPOVER}, zoom = 2.7, ease = 'inout'},
         {beat = 53.5, zoom = 2.7162, ease = 'linear'},
         {beat = 54.12, look = {574, 219}, zoom = 2.05, ease = 'out'},
         {beat = 54.5, look = {574, 219}, zoom = 2.05, ease = 'linear'},
         {beat = 55.27, look = {316, 205}, zoom = 2.86, ease = 'out'},
         {beat = 55.5, look = {316, 205}, zoom = 2.86, ease = 'linear'},
         {beat = 56, look = {312, 128, POPOVER}, zoom = 3.36, ease = 'out'},
         {beat = 57.5, look = {312, 128, POPOVER}, zoom = 3.36, ease = 'linear'},
         {beat = 58, look = {358, 274}, zoom = 2.34, focus = {307, 239, 0}, aperture = 8, ease = 'out'},
         {beat = 58.82, focus = {320, 265, 90}, dim = 0.54, aperture = 15, ease = 'out'},
         {beat = 59.3, focus = {346, 309, 94}, dim = 0.5, aperture = 15, ease = 'linear'},
         landed()
      ),
      lifts = {
         {track = 'search', radius = 14, quiet = true,
            height = {{48, 0}, {48.5, POPOVER, 'out'}, {53.45, POPOVER}, {53.5, 0, 'in'}}},
         {track = 'hover', radius = 10, quiet = true,
            height = {{55.5, 0}, {55.9, POPOVER, 'out'}, {57.45, POPOVER}, {57.5, 0, 'in'}}},
         {box = {57, 219.5, 500, 40}, radius = 5, tint = 0.05,
            height = {{58, 0}, {58.68, 88, 'out'}, {59.26, 96, 'linear'}, {60, 0, 'in'}},
            to = {track = 'added', at = {{58.24, 0}, {59.84, 1, 'inout'}}, radius = 4}},
      },
      cues = {{beat = 59, kind = 'tick', gain = -5}},
   },
   {
      -- Stage, type and commit. Hold the graph while HEAD changes in place.
      take = 'review', from = 60, to = 70,
      media = {{60, 0}, {62, 2}, {63.5, 4}, {64, 4.5}, {66, 8.5}, {67, 10}, {68.5, 12}, {69.5, 15.5}, {70, 16}},
      camera = {
         right(landed()),
         {beat = 62, focus = {361, 345, 0}, ease = 'linear'},
         {beat = 62.65, look = {851, 237}, zoom = 3.32, aperture = 11, ease = 'out'},
         {beat = 63.5, look = {851, 237}, zoom = 3.32, ease = 'linear'},
         {beat = 64.1, look = {877, 565}, zoom = 4.07, aperture = 9, ease = 'out'},
         {beat = 67, look = {877, 565}, zoom = 4.07, ease = 'linear'},
         {beat = 67.72, look = {495, 232}, zoom = 1.74, aperture = 5, ease = 'out'},
         {beat = 69.5, look = {495, 232}, zoom = 1.74, ease = 'linear'},
         {beat = 70, look = {495 + 2 * WHIP, 232}, zoom = 1.74, ease = 'in'},
      },
      cues = {{beat = 60, kind = 'land'}, {beat = 69.75, kind = 'whip'}},
   },
   D.verify(70),
   board,
   D.all(84, {beat = 84, look = {768, 190}, zoom = 3.4, aperture = 14}),
   {
      -- From the paper to the same route on the atlas. The map changes shape
      -- before the window changes; both pages stay still underneath it.
      take = 'paper', from = 96, to = 101,
      over = {take = 'browser', start = -5, mix = {{100.43478261, 0}, {101, 1}}},
      camera = travelled(
         left{beat = 96, look = {-435, 166}, zoom = 4.35, aperture = 11},
         {beat = 96.5, look = {190, 166}, ease = 'out'},
         {on = 97.25, over = 0.66, look = {505, 257}, zoom = 2.77, aperture = 7},
         {beat = 99.46, zoom = 2.788282, ease = 'linear'},
         {beat = 100.22826087, look = {799, 330}, zoom = 2.64, ease = 'inout'},
         {beat = 101, look = {830, 338}, zoom = 2.77, ease = 'linear'}
      ),
      lifts = {{box = {647, 100, 368, 488}, radius = 3,
         height = {{99.5, 0}, {100.2173913, 54}, {101, 0, 'in'}},
         to = {box = {465, 107, 522, 522}, radius = 3, at = {{100.13043478, 0}, {101, 1}}}}},
   },
   {
      take = 'browser', from = 101, to = 104,
      camera = {
         left{beat = 101, look = {830, 338}, zoom = 2.77, aperture = 7},
         {beat = 101.87, look = {523, 329}, zoom = 1.76, aperture = 7, ease = 'out'},
         {beat = 103.5, look = {523, 329}, zoom = 1.76, ease = 'linear'},
         {beat = 104, look = {523 + 2 * WHIP, 329}, zoom = 1.76, ease = 'in'},
      },
      cues = {{beat = 103.75, kind = 'whip'}},
   },
   {
      -- Lift the plotted output on the last sixteenth of the scroll.
      take = 'notebook', from = 104, to = 108,
      camera = travelled(
         right{beat = 104, look = {390 - WHIP, 137}, zoom = 3.37, aperture = 10},
         {beat = 104.5, look = {390, 137}, ease = 'out'},
         {on = 104.92, over = 0.85, look = {470, 211}, zoom = 2.76, ease = 'inout'},
         {on = 105.8, over = 0.65, look = {542, 419, 43}, zoom = 2.02, dim = 0.7, aperture = 6},
         {on = 107.5, over = 0.5, look = {542 + WHIP, 419, 43}, ease = 'in'}
      ),
      lifts = {{track = 'output', radius = 6, height = {{105.75, 0}, {106.46, 43}, {108, 43}}}},
      cues = {{beat = 107.75, kind = 'whip'}},
   },
   {
      -- Let the palette fall away and square up to the bird in the photograph.
      take = 'station', from = 108, to = 112,
      camera = travelled(
         left{beat = 108, look = {520 - WHIP, 184}, zoom = 3.31, aperture = 12},
         {beat = 108.5, look = {520, 184}, ease = 'out'},
         {on = 109.5, over = 0.56, look = {542, 298}, zoom = 1.81, pitch = 27, yaw = -11, aperture = 7},
         {on = 110.49, over = 0.97, look = {611, 369}, zoom = 3.45, pitch = 0, yaw = 0, aperture = 0, ease = 'inout'}
      ),
      lifts = {{box = {350, 64, 366, 248}, radius = 16, quiet = true,
         height = {{108, POPOVER}, {109.22, POPOVER}, {109.5, 0, 'in'}}}},
      cues = {{beat = 111, kind = 'whip', gain = -5}},
   },
}

-- Initialize the light before the first dimming move.
for _, shot in ipairs(shots) do
   local first = shot.camera[1]
   first.ambient, first.dim = 0.05, 1
end

return {
   width = 1920, height = 1080, fps = fixtures.fps, bpm = fixtures.bpm,
   out = out .. 'Cadence-Inline.mp4', takes = takes, shots = shots, fadeIn = 1, fadeOut = 3,
   card = D.card(112, 128, 119, 122, {
      isolate = 111.46, settle = 112.9, channel = 'blue-red', threshold = 24, iconHeight = 65,
   }),
   music = out .. 'score.wav', silent = true, tail = 2.5,
   sections = {
      {name = 'open', bars = 2, kind = 'intro'},
      {name = 'ask', bars = 3, kind = 'groove', level = 1, enter = 'drop'},
      {name = 'agent', bars = 5, kind = 'groove', level = 2, exit = 'fill'},
      {name = 'green', bars = 2, kind = 'groove', level = 2},
      {name = 'find', bars = 2, kind = 'groove', level = 2, thin = true},
      {name = 'transfer', bars = 1, kind = 'groove', level = 2, exit = 'fill'},
      {name = 'review', bars = 2, kind = 'groove', level = 3, enter = 'drop'},
      {name = 'close', bars = 4, kind = 'groove', level = 3, exit = 'break'},
      {name = 'all', bars = 2, kind = 'build'},
      {name = 'field', bars = 5, kind = 'groove', level = 3, enter = 'drop', exit = 'stop'},
      {name = 'end', bars = 4, kind = 'outro'},
   },
}
