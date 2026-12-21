-- Open the year's track in the Database block and read out the southbound crossing.
local G = film.include('grid.lua')
local S = film.include('story.lua')

local FILE = 'data/tracks.csv'
local TABLE = '.sq-br-grid .gr-corner, .sq-br-grid .gr-h, .sq-br-grid .gr-row:nth-of-type(15) > *'
-- Size the sheet to leave all three columns visible, then close it for the reveal.
local BLOCK = {
   'focus right', 'zoom',
   'sqlite browse width day 100', 'sqlite browse width lat 100', 'sqlite browse width lon 100',
   'sqlite sheet plot', 'hover ".sq-grip"', 'down', 'move 372 300', 'up', 'move 520 22',
   'sqlite plot x "day"', 'sqlite plot y1 "lat"', 'sqlite sheet off', 'wait 600',
}

local function take()
   local shot = G.take('verify', { size = S.DESK })
   -- Start the Files palette's checkout walk before the test run.
   shot:before(S.desk('committed'), 'key Meta+p', 'key Escape', S.tested(false))
   shot:key(0, 'Meta+p'):cue(0, 'pop')
   shot:type(0.5, 'tracks', 4)
   shot:key(2, 'Enter'):sync(2, 'file wait', BLOCK):cue(2, 'enter')
   shot:key(4, 'Alt+Meta+d'):cue(4, 'pop')
   shot:at(6, 'move 549 304'):cue(6, 'tick')
   shot:track('palette', '#pal .tn-cmdk')
      :track('row', '#pal .ck-item.sel')
      :track('table', TABLE, 'all')
      :track('plot', '.sq-pl-chart')
      :track('readout', '.sq-pl-readout.on')
   return shot:finish(8)
end

local function staged()
   return G.concat(`file open {S.fromFixtures(FILE)} split`, BLOCK, 'sqlite sheet plot', 'sqlite plot hover 30')
end

return { take = take, staged = staged }
