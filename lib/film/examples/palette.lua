-- tern film lib/film/examples/palette.lua --draft --out palette.mp4
-- Replace --draft with --sheet 1,3,6,9 --out palette.png to check the framing.
local movie = film {bpm = 120, fps = 60, style = 'studio', fadeIn = 0.6, fadeOut = 1}

local function palette(name, dark, query)
   local take = movie:take(name, {width = 1040, height = 660, dark = dark})
   take:before('ready', 'wait 250'):track('palette', '#pal .cmdk')
   take:at(0.5):key('Meta+k'):cue('pop')
   take:at(1.5):type(query, 6)
   take:at(3):cue('lift'):finish(6)
end

palette('commands', true, 'split')
palette('appearance', false, 'theme')
for i, name in ipairs(movie.order) do
   local start = (i - 1) * 6
   movie:shot(name, start, start + 6, {
      transition = i == 1 and 'cut' or 'whip',
      camera = {
         {beat = start, target = 'window', pitch = 30, yaw = i == 1 and -12 or 12, aperture = 8, z = 0},
         {beat = start + 1.4, target = 'palette', padding = 0.12, ease = 'out'},
         {beat = start + 3, z = 0, dim = 1},
         {beat = start + 3.5, z = 44, dim = 0.56},
         {beat = start + 5, z = 44, dim = 0.56},
         {beat = start + 5.6, z = 0, dim = 1},
      },
      lifts = {film.lift('palette', start + 3, 2.6, 44)},
   })
end
movie:take('outro', {title = 'Tern', subtitle = 'Command palette'}):finish(4)
movie:shot('outro', 12, 16, {transition = 'dissolve'})
return movie
