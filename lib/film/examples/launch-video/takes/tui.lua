-- Hold the real cell-drawn welcome until the cut to Tern's own view.
local G = film.include('grid.lua')
local S = film.include('story.lua')
local T = film.include('turn.lua')

local function take(tools)
   local shot = G.take('tui', { size = S.DESK })
   return shot:before(S.desk('broken'), T.welcome(tools, T.turn(tools))):finish(8)
end

local function staged()
   return { 'surface-play ' .. G.quote(T.TUI) }
end

return { take = take, staged = staged }
