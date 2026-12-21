-- Reopen the six takes as tabs, peek through them, then have Carly regroup their blocks.
local G = film.include('grid.lua')
local S = film.include('story.lua')
local T = film.include('turn.lua')
local session = film.include('takes/agent.lua').staged
local TABS = {
   film.include('takes/green.lua').staged,
   film.include('takes/find.lua').staged,
   film.include('takes/review.lua').staged,
   film.include('takes/verify.lua').staged,
   film.include('takes/board.lua').staged,
}

local ASK = 'Put it all on one tab'
local STEP = 'Arrange tabs'
local SAID = 'All six on one tab, **sterna**. The idle shells are in *Other*.'

-- The first two blocks are shells. Each later block opens beside its tab's idle shell.
local OUTLINED = { '[2] agent terminal', '[4] terminal', '[8] file', '[12] git', '[16] database', '[20] board' }
local ARRANGE = {
   tabs = { {
      name = 'sterna', color = 'teal', split = 'grid',
      -- Chat and tests over the editor; commit and board over the wider plot.
      blocks = { 2, 4, 8, 12, 20, 16 },
   } },
   rest = 'last',
}

local function take(tools)
   T.turn(tools)
   local shot = G.take('all', { size = S.DESK })
   shot:before(S.desk('fixed'), session())
   for _, tab in ipairs(TABS) do
      shot:before('tab new', 'ready', 'run ' .. G.quote(S.shell()), 'ready', tab())
   end
   -- Restore the board's keyboard focus ring and check the outline before filming.
   shot:before('key ArrowDown', 'key ArrowUp', 'carly open', 'carly context')
   for _, block in ipairs(OUTLINED) do
      shot:before('carly last ' .. G.quote(block))
   end
   shot:before('carly new', 'carly close', 'move 400 620', 'wait 1200')

   shot:key(0, 'Ctrl+Alt+ArrowDown'):cue(0, 'pop')
   for beat = 1, 3 do
      shot:key(beat, 'ArrowLeft'):cue(beat, 'tick')
   end
   shot:key(3.75, 'Escape')
   shot:at(4, 'keydown Meta', 'keyup Meta', 'keydown Meta', 'keyup Meta'):cue(4, 'pop')
   shot:type(4.5, ASK, 12)
   shot:at(6.5, 'carly ask ' .. G.quote(ASK)):cue(6.5, 'enter')
   shot:at(7.25, 'carly step run ' .. G.quote(STEP))
   shot:at(8, 'carly tool arrange ' .. film.host.json(ARRANGE))
   shot:at(8.75, 'carly step ok ' .. G.quote(STEP))
   shot:at(9.5, 'carly reply ' .. G.quote(SAID)):cue(9.5, 'tick')

   shot:track('strip', '.tp-strip')
   for i = 1, 1 + #TABS do
      shot:track(`card{i}`, '.tp-card', i - 1)
   end
   shot:track('pill', '.cy-pill'):track('said', '.cy-card')
   for i = 1, #OUTLINED do
      shot:track(`pane{i}`, '.tn-pane', i - 1)
   end
   return shot:finish(12)
end

return { take = take }
