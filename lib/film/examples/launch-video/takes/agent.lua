-- The first turn: omp finds the failed crossing test and fixes equator.
local G = film.include('grid.lua')
local S = film.include('story.lua')
local T = film.include('turn.lua')

local EXPLANATION = '.sf-main > .sf-col > .sf-md'

local function take(tools)
   local shot = G.take('agent', { size = S.DESK })
   shot:before(S.desk('broken'), T.UNFOLD, T.INTRO):pace(0, 3, 0.5):pace(17.75, 19.75, 1.8)
   local replay = T.replay(shot, T.turn(tools)):open(0, 'prompt.0')
   replay:type(8, 'prompt', 12)
   replay:jump(12, 'sent'):jump(14, 'bash1'):stream(14.25, 15.5, 'red.6'):jump(16, 'failed')
   replay:stream(16.5, 17.25, 'thought'):jump(17.5, 'seen')
   -- Let the diagram finish drawing before the equation replaces its lower margin.
   replay:jump(17.75, 'worded'):jump(18.1, 'drawn'):jump(19.65, 'explained'):jump(22, 'edited')
   shot:cue(20, 'tick')
   replay:jump(24, 'bash2'):jump(24.5, 'built')
   for i = 1, #S.TESTS do
      replay:jump(25 + (i - 1) / 2, `green.{i}`)
   end
   replay:jump(28, 'passed'):stream(28.5, 30.5, 'answered')
   shot:cue(12, 'send'):cue(16, 'fail'):cue(28, 'pass')
   shot:track('mark', '.sf-main .sf-image')
      :track('composer', '[data-role="omp.editor"]')
      :track('chips', '[data-role="omp.composer.bar"]')
      :track('bubble', '[data-role="omp.user"] > .sf-card-body')
      :track('bash1', '[data-role="omp.tool.bash"]')
      :track('thinking', '[data-role^="omp.thinking"]')
      :track('read', '[data-role="omp.tool.read"]')
      :track('explain', EXPLANATION .. ' p')
      :track('figure', EXPLANATION .. ' figure')
      :track('equation', EXPLANATION .. ' .math-display')
      :track('edit', '[data-role="omp.tool.edit"]')
      :track('bash2', '[data-role="omp.tool.bash"]', 'last')
      :track('answer', EXPLANATION, 'last')
   return shot:finish(32)
end

local function staged()
   return T.staged('fixed')
end

return { take = take, staged = staged }
