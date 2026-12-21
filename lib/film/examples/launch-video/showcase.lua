-- Prepare once with `target/debug/tern film --run lib/film/examples/launch-video/film.lua --prepare`.
-- Then: target/release/tern film lib/film/examples/launch-video/showcase.lua --dir . --draft
-- Camera, lift and cue keys are film beats; start is the take's beat at the cut.
local D = film.include('direction.lua')
local out = D.OUT .. '/'
local fixtures = film.data or film.read(out .. 'fixtures.json')
local takes = fixtures.takes
local travelled, left, right = D.travelled, D.left, D.right
local WHIP, SWING, POPOVER = D.WHIP, D.SWING, D.POPOVER

-- The browser's native view is captured by the fixture builder, not the headless app.
-- Lay its picture flush into the moving page, with a brief fade as loading completes.
local function inlays(take, offset)
   local lifts = {}
   for _, page in ipairs(take.inlays or {}) do
      local at = page.from + offset
      table.insert(lifts, {
         track = page.track, picture = page.file, radius = 0, quiet = true,
         height = {{offset, 0.05}}, shown = {{at, 0}, {at + 0.2, 1, 'out'}},
      })
   end
   take.inlays = nil
   return lifts
end

if fixtures.preview then
   local take = takes[fixtures.preview]
   return D.preview(fixtures, take.inlays and inlays(take, 0))
end

local FIND, REVIEW, VERIFY, BOARD = 52, 68, 84, 92
local MORE, ALL, PHONE, END = 100, 116, 128, 144

local shots = {
   D.opening(),
   D.agent({
      {on = 20, over = 0.75, look = {836, 326}, zoom = 3.2},
      {on = 22, look = {400, 330}, zoom = 2.3},
      {beat = 23.9, look = {400, 300}, zoom = 2.4, ease = 'linear'},
      {on = 24, over = 0.6, look = {360, 360}, zoom = 2.9},
      -- Stop down for the figure, follow it up, then focus on the interpolated day.
      {on = 25.5, over = 0.8, look = {520, 326}, zoom = 2.7, aperture = 7},
      {beat = 27.55, look = {520, 334}, zoom = 2.9, ease = 'linear'},
      {beat = 27.9, look = {520, 304}, zoom = 2.85},
      {on = 28, over = 0.67, look = {520, 426}, zoom = 4.65},
      {beat = 29.95, look = {520, 431}, zoom = 4.92, ease = 'linear'},
      {on = 30, over = 0.6, look = {392, 366, 90}, zoom = 2.6, dim = 0.65, aperture = 14},
      {beat = 31.9, look = {420, 366, 90}, zoom = 2.85, ease = 'linear'},
   }, {track = 'edit', radius = 10, tint = 0.03,
      height = {{30, 0}, {30.65, 90}, {31.9, 90}, {32.4, 0, 'in'}}}),
   D.green(FIND, 0.75,
      {beat = 47.9, look = {318, 240}, zoom = 3.0, ease = 'linear'},
      {on = 48, look = {820, 124}, zoom = 3.6},
      {on = 49, over = 0.6, look = {300, 214}, zoom = 3.0},
      {on = 51, over = 0.8, look = {845, 204}, zoom = 3.05, ease = 'inout'},
      {beat = FIND, look = {850, 202}, zoom = 3.1, ease = 'linear'}
   ),
   {
      -- Down through the hits to the editor, then carry the painted selection to the diff.
      take = 'find', from = FIND, to = REVIEW, start = 0,
      over = {take = 'review', start = -16, mix = {{FIND + 15.3, 0}, {FIND + 15.9, 1}}},
      camera = D.search(
         {beat = FIND, look = {850, 202}, zoom = 3.1, aperture = 14},
         {beat = FIND + 5.5, look = {500, 300, POPOVER}, zoom = 2.7, ease = 'inout'},
         {on = FIND + 6, over = 0.6, look = {770, 250, 0}, zoom = 2.2},
         {on = FIND + 7, over = 0.9, look = {330, 230, 0}, zoom = 2.5},
         {on = FIND + 9, over = 0.6, look = {312, 106, POPOVER}, zoom = 3.3},
         {on = FIND + 11.5, over = 0.5, look = {320, 200, 0}, zoom = 2.9, ease = 'inout'},
         {on = FIND + 12, look = {300, 240, 70}, zoom = 3.1, dim = 0.7},
         {beat = FIND + 15.2, look = {307, 240, 70}, zoom = 3.4, ease = 'linear'},
         {beat = FIND + 15.6, look = {334, 292, 150}, zoom = 3.0, dim = 0.35, ease = 'in'},
         {beat = REVIEW, look = {361.5, 344.6, 0}, zoom = 2.7, dim = 1, ease = 'in'}
      ),
      lifts = {
         {track = 'search', radius = 14, quiet = true,
            height = {{FIND, 0}, {FIND + 0.5, POPOVER, 'out'}, {FIND + 5.9, POPOVER}, {FIND + 6, 0, 'in'}}},
         {track = 'hover', radius = 10, quiet = true,
            height = {{FIND + 9, 0}, {FIND + 9.4, POPOVER, 'out'}, {FIND + 11.4, POPOVER}, {FIND + 11.5, 0, 'in'}}},
         {box = {57, 219.5, 500, 40}, radius = 5, tint = 0.05,
            height = {{FIND + 12, 0}, {FIND + 12.75, 70}, {FIND + 15.2, 70}, {FIND + 15.6, 150, 'in'}, {REVIEW, 0, 'in'}},
            to = {track = 'added', at = {{FIND + 15.2, 0}, {FIND + 15.9, 1}}, radius = 4}},
      },
   },
   {
      -- The two added lines where they landed, file staged, message, commit atop the graph.
      take = 'review', from = REVIEW, to = VERIFY, start = 0,
      camera = travelled(
         right{beat = REVIEW, look = {361.5, 344.6}, zoom = 2.7, aperture = 14},
         {on = REVIEW + 2, over = 0.6, look = {889, 241}, zoom = 3.5},
         {on = REVIEW + 4, over = 0.6, look = {889, 537}, zoom = 3.9},
         {beat = REVIEW + 8.5, look = {900, 538}, zoom = 4.2, ease = 'linear'},
         {on = REVIEW + 8.75, over = 0.6, look = {923, 630}, zoom = 4.3},
         {on = REVIEW + 10, look = {340, 196}, zoom = 2.5},
         {on = REVIEW + 11, over = 0.6, look = {340, 170}, zoom = 3.0},
         {on = REVIEW + 12, look = {858, 190}, zoom = 2.9},
         {beat = VERIFY - SWING, look = {858, 222}, zoom = 3.2, ease = 'linear'},
         {beat = VERIFY, look = {858 + WHIP, 222}, ease = 'in'}
      ),
      cues = {{beat = REVIEW, kind = 'land'}, {beat = VERIFY - 0.25, kind = 'whip'}},
   },
   D.verify(VERIFY),
   D.board(BOARD, MORE),
   -- A bar each, a whip between them: what else lives in the window.
   {
      take = 'paper', from = MORE, to = MORE + 4, start = 0,
      camera = travelled(
         left{beat = MORE, look = {126 - WHIP, 168}, zoom = 3.4, aperture = 14},
         {beat = MORE + SWING, look = {126, 168}, ease = 'out'},
         {on = MORE + 1, over = 0.75, look = {450, 263}, zoom = 2.5},
         {on = MORE + 2, over = 1.4, look = {838, 344}, zoom = 2.7, ease = 'inout'},
         {on = MORE + 4 - SWING, over = SWING, look = {838 + WHIP, 344}, ease = 'in'}
      ),
      cues = {{beat = MORE + 3.75, kind = 'whip'}},
   },
   {
      take = 'browser', from = MORE + 4, to = MORE + 8, start = 0,
      camera = travelled(
         right{beat = MORE + 4, look = {720 - WHIP, 66}, zoom = 3.4, aperture = 14},
         {beat = MORE + 4 + SWING, look = {720, 66}, ease = 'out'},
         {beat = MORE + 5.9, look = {740, 68}, zoom = 3.6, ease = 'linear'},
         -- Sent: back and down onto the page as it comes in.
         {on = MORE + 6, over = 0.9, look = {729, 330}, zoom = 2.35},
         {on = MORE + 8 - SWING, over = SWING, look = {729 + WHIP, 344}, ease = 'in'}
      ),
      lifts = inlays(takes.browser, MORE + 4),
      cues = {{beat = MORE + 7.75, kind = 'whip'}},
   },
   {
      take = 'notebook', from = MORE + 8, to = MORE + 12, start = 0,
      camera = travelled(
         left{beat = MORE + 8, look = {380 - WHIP, 280}, zoom = 2.5, aperture = 14},
         {beat = MORE + 8 + SWING, look = {380, 280}, ease = 'out'},
         {on = MORE + 10, over = 1.25, look = {553, 431}, zoom = 2.05, ease = 'inout'},
         {on = MORE + 12 - SWING, over = SWING, look = {553 + WHIP, 431}, ease = 'in'}
      ),
      cues = {{beat = MORE + 11.75, kind = 'whip'}},
   },
   {
      take = 'remote', from = MORE + 12, to = ALL, start = 0,
      camera = travelled(
         right{beat = MORE + 12, look = {520 - WHIP, 262}, zoom = 2.6, aperture = 14},
         {beat = MORE + 12 + SWING, look = {520, 262}, ease = 'out'},
         {beat = MORE + 13.9, look = {520, 300}, zoom = 2.8, ease = 'linear'},
         {on = MORE + 14, over = 0.6, look = {520, 600}, zoom = 3.1},
         {on = MORE + 15, over = 0.6, look = {729, 330}, zoom = 1.95},
         {on = ALL - SWING, over = SWING, look = {729 + WHIP, 330}, ease = 'in'}
      ),
      cues = {{beat = ALL - 0.25, kind = 'whip'}},
   },
   D.all(ALL),
   {
      -- Same session, from the phone: ship it, push, tag, pull back.
      take = 'phone', from = PHONE, to = END, start = 0,
      camera = travelled(
         {beat = PHONE, look = {195 - WHIP, 690}, zoom = 2.5, pitch = 28, yaw = -20, aperture = 14},
         {beat = PHONE + SWING, look = {195, 690}, ease = 'out'},
         {on = PHONE + 1, look = {170, 700}, zoom = 4.2},
         {beat = PHONE + 3.9, look = {190, 702}, zoom = 4.5, ease = 'linear'},
         {on = PHONE + 4, over = 0.75, look = {215, 560}, zoom = 3.3},
         {on = PHONE + 5, over = 1.5, look = {195, 500}, zoom = 3.3, ease = 'inout'},
         {on = PHONE + 8, over = 0.6, look = {195, 480}, zoom = 3.4},
         {on = PHONE + 9, over = 1, look = {195, 610}, zoom = 3.9, ease = 'inout'},
         {on = PHONE + 12, over = 4, look = {195, 430}, zoom = 1.3, ease = 'inout'}
      ),
   },
}

return {
   width = 1920, height = 1080, fps = fixtures.fps, bpm = fixtures.bpm,
   out = out .. 'tern-showcase.mp4', takes = takes, shots = shots, fadeIn = 1, fadeOut = 3,
   card = D.card(END, END + 20, END + 8, END + 12),
   -- The original 41-bar arrangement. The premix already includes every lift, tap and cut.
   music = out .. 'score.wav', silent = true, tail = 2.5,
   sections = {
      {name = 'open', bars = 2, kind = 'intro'},
      {name = 'ask', bars = 3, kind = 'groove', level = 1, enter = 'drop'},
      {name = 'agent', bars = 5, kind = 'groove', level = 2, exit = 'fill'},
      {name = 'green', bars = 3, kind = 'groove', level = 2},
      {name = 'find', bars = 4, kind = 'groove', level = 2, thin = true, exit = 'fill'},
      {name = 'review', bars = 4, kind = 'groove', level = 3, enter = 'drop'},
      {name = 'close', bars = 4, kind = 'groove', level = 3},
      {name = 'more', bars = 4, kind = 'groove', level = 3, exit = 'break'},
      {name = 'all', bars = 2, kind = 'build'},
      {name = 'phone', bars = 5, kind = 'groove', level = 3, enter = 'drop', exit = 'stop'},
      {name = 'end', bars = 5, kind = 'outro'},
   },
}
