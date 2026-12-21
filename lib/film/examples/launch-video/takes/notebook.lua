local h = film.host
local G = film.include('grid.lua')
local S = film.include('story.lua')

-- The actual Python cells shown and executed in the notebook block.
local TITLE = '# Tag 4172 · Equator crossings\n\nArctic tern  ·  Latitude recorded every two days'
local LOAD = [=[
from csv import DictReader
from itertools import pairwise
from migration import latitude_strip

with open("tracks.csv") as f:
    fixes = [(int(r["day"]), float(r["lat"])) for r in DictReader(f)]]=]
local SOLVE = [=[
crossings = [t + (u - t) * a / (a - b)
             for (t, a), (u, b) in pairwise(fixes) if a * b < 0]
latitude_strip(fixes, crossings)]=]

-- Jupyter's display protocol fills the plate with the values from the live calculation.
local DISPLAY = [=[
from pathlib import Path


class latitude_strip:
    def __init__(self, fixes, crossings):
        plate = Path(__file__).with_name("latitude.svg").read_text(encoding="utf-8")
        self.svg = plate.format(start=fixes[0][0], crossings=crossings)

    def _repr_svg_(self):
        return self.svg
]=]

local function prop()
   local route = film.include('takes/route.lua')
   local strip = film.include('takes/migration.lua').strip(route)
   local function code(id, source)
      return { id = id, cell_type = 'code', metadata = {}, source = source, execution_count = h.null, outputs = h.array({}) }
   end
   local notebook = h.json({
      nbformat = 4,
      nbformat_minor = 5,
      metadata = { kernelspec = { name = 'python3', language = 'python', display_name = 'Python 3' } },
      cells = {
         { id = 'tag', cell_type = 'markdown', metadata = {}, source = TITLE },
         code('fixes', LOAD),
         code('crossings', SOLVE),
      },
   })
   local digest = h.hash(table.concat({ notebook, DISPLAY, strip, route.csv }, '\n'))
   local dir = G.join(S.SCRATCH_DIR, 'notebook', digest)
   -- Publish the notebook last: its presence means all its inputs are in place.
   if not h.exists(dir .. '/crossings.ipynb') then
      h.write(dir .. '/tracks.csv', route.csv)
      h.write(dir .. '/latitude.svg', strip)
      h.write(dir .. '/migration.py', DISPLAY)
      h.write(dir .. '/crossings.ipynb', notebook)
   end
   return dir
end

local function open(folder)
   local file = S.fromFixtures(folder .. '/crossings.ipynb')
   return { 'file open ' .. file .. ' split', 'focus right', 'notebook wait' }
end

local function glide(t, start)
   local frames = math.round(G.BEAT * G.FPS / 1000)
   local previous = 0
   for frame = 1, frames do
      local offset = 206 * G.ease(frame / frames)
      t:at(start + frame / frames, string.format('wheel 0 %.2f', offset - previous))
      previous = offset
   end
end

local function take()
   local t = G.take('notebook', { size = S.DESK })
   local opened = open('lab')
   local stage = 'cp -R ' .. G.shell(prop()) .. ' lab'
   t:before(
      S.desk('committed'),
      'run ' .. G.quote(stage) .. ' done',
      'ready',
      -- Warm the kernel and import cache; reopen so no previous execution times show.
      opened,
      'notebook run all',
      'notebook wait',
      'close',
      opened,
      'notebook restart',
      'notebook wait',
      'zoom',
      'notebook select 1',
      'move 1004 320',
      'wait 600'
   )
   t:key(1, 'Shift+Enter'):sync(1, 'notebook wait'):cue(1, 'enter')
   -- Run in place: Shift+Enter would insert another cell beneath the strip.
   t:key(2, 'Meta+Enter'):sync(2, 'notebook wait'):cue(2, 'enter')
   glide(t, 2.25)
   t:track('notebook', '.tn-nb')
      :track('heading', '.nb-cell.kmd')
      :track('fixes', '.nb-cell.kcode')
      :track('crossings', '.nb-cell.kcode', 1)
      :track('output', '.nbo-img')
   return t:finish(4)
end

return { take = take, open = open, glide = glide }
