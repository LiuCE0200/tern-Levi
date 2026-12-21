-- Run the tests again at the native prompt, then unfold the test lens.
local G = film.include('grid.lua')
local S = film.include('story.lua')

local function take()
   local shot = G.take('green', { size = S.DESK })
   shot:before(S.desk('fixed'))
   shot:type(1, 'cargo test', 4)
   shot:key(4, 'Enter'):cue(4, 'enter')
   -- Each key advances the shell's cargo by a piece, then one more ends the run.
   local run = S.testRun(false)
   for i = 1, #run - 1 do
      local beat = 4 + i / 2
      shot:at(beat, 'type "."'):sync(beat, S.shown(run[i]))
   end
   shot:at(8, 'type "."'):sync(8, S.shown(run[#run])):at(8, 'type "."'):sync(8, 'ready', 'git-read'):cue(8, 'pass')
   shot:at(9, S.LIST_TESTS):cue(9, 'tick')
   shot:track('lens', '.sf-block'):track('meter', '.sf-block-body .sf-row'):track('tests', '.sf-block .sf-item', 'all')
   return shot:finish(12)
end

local function staged()
   return G.concat(S.tested(false), S.LIST_TESTS)
end

return { take = take, staged = staged }
