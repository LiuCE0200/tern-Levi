-- Continue the first turn on the phone: tap the folded composer and ship it.
local G = film.include('grid.lua')
local S = film.include('story.lua')
local T = film.include('turn.lua')

local COMPOSER = '[data-role="omp.editor"]'

local function take(tools)
   local shot = G.take('phone', { size = { 390, 844 }, scale = 5, radius = 47 })
   shot:before('phone', 'home-indicator 34', 'theme dark "anthracite"', 'ready',
      'run ' .. G.quote(S.checkout('committed')), 'ready', T.UNFOLD)
   local replay = T.replay(shot, T.turn(tools)):shown('ship.0')
   shot:at(1, 'click ' .. G.quote(COMPOSER))
   replay:type(2, 'ship', 4)
   replay:jump(4, 'asked'):jump(5, 'push'):jump(6, 'packed'):jump(7, 'landed'):jump(8, 'pushed'):stream(9, 10, 'said')
   shot:cue(4, 'send'):cue(8, 'pass')
   shot:track('screen', '#tn-ph-win')
      :track('composer', COMPOSER)
      :track('chips', '[data-role="omp.composer.bar"]')
      :track('bubble', '[data-role="omp.user"] > .sf-card-body', 'last')
      :track('bash', '[data-role="omp.tool.bash"]', 'last')
      :track('answer', '.sf-main > .sf-col > .sf-md', 'last')
   return shot:finish(16)
end

local function staged()
   return T.staged('shipped')
end

return { take = take, staged = staged }
