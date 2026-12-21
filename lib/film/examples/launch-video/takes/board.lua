-- Select the bug in Doing, then let the cut fly it into Done.
local G = film.include('grid.lua')
local S = film.include('story.lua')

local OPENED = { 'plugins run new_board_block', 'wait 400', 'board wait', 'zoom' }
-- Once moved, the selected card follows Doing's new first card in the document.
local STORY_CARD = '.bd-lane:nth-of-type(2) .bd-card:nth-of-type(1), .bd-card.cur'

local function take()
   local shot = G.take('board', { size = S.DESK })
   shot:before(S.desk('committed'), OPENED, 'board lane 1', 'wait 600')
   shot:key(2, 'ArrowDown'):cue(2, 'tick')
   shot:key(4, 'Alt+ArrowRight'):sync(4, 'wait 600'):cue(4, 'land')
   shot:track('card', STORY_CARD, 'last')
      :track('doing', '.bd-lane:nth-of-type(2)')
      :track('done', '.bd-lane.done-lane')
      :track('board', '.tn-board')
   return shot:finish(8)
end

local function staged()
   return G.concat(OPENED, 'board select ' .. G.quote(S.CARD), 'board key move_right', 'board wait')
end

return { take = take, staged = staged }
