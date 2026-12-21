-- The paper is a single landscape leaf, read at fit-width beside the project tree.
local h = film.host
local G = film.include('grid.lua')
local S = film.include('story.lua')

local leaf = [=[
#set page(width: 756pt, height: 504pt, margin: 0pt, fill: rgb("faf9f3"))
#set document(title: "An Arctic tern at the equator", author: ("Noor Haddad", "Ada Okafor"))
#set text(font: "Geist", fill: rgb("112c32"), top-edge: "cap-height", bottom-edge: "baseline")
#let at(x, y, body) = place(top + left, dx: x * 1pt, dy: y * 1pt, body)
#let teal = rgb("147567")
#let orange = rgb("ff9451")
#let cyan = rgb("4ad4c1")
#let white = rgb("faf9f3")
#let serif = "STIX Two Text"

#at(36, 27, image(bytes("<svg xmlns='http://www.w3.org/2000/svg' width='54' height='28' viewBox='0 0 54 28'><path fill='#112c32' d='M0 10Q14 8 21 11Q16 4 4 0Q20 2 28 11Q34 10 39 12L49 15L40 15Q34 18 29 18Q38 22 54 27Q37 27 23 19L19 16L0 22L14 14Z'/></svg>"), width: 49pt))
#at(96, 35, text(size: 12pt, weight: 670, tracking: 1.6pt)[STERNA])
#at(259, 36, text(size: 11pt, weight: 500)[Field notes  /  07])
#at(36, 67, line(length: 304pt, stroke: 0.9pt))
#at(36, 95, text(size: 12pt, weight: 600, fill: teal, tracking: 1pt)[TAG 4172])
#at(232, 94, text(font: serif, size: 15pt, style: "italic")[Sterna paradisaea])
#at(34, 128, text(font: serif, size: 49pt, tracking: -1.6pt)[An Arctic tern])
#at(34, 176, text(font: serif, size: 49pt, tracking: -1.6pt)[at the equator])
#at(36, 235, text(size: 14pt, weight: 550)[Noor Haddad & Ada Okafor])
#at(36, 276, block(width: 302pt)[
  #set text(font: serif, size: 17pt)
  #set par(leading: 8pt)
  The last fix north of the equator put the bird at @north@° N on day @before@. Two days later it was already @south@° S.

  Linear interpolation puts the crossing on *day @day@* at @lon@° W, east of the route the bird took on its return.
])
#at(36, 439, line(length: 304pt, stroke: 0.6pt + rgb("79908c")))
#at(36, 458, text(size: 12pt, weight: 600, fill: teal)[Fig. 1])
#at(84, 458, text(size: 12pt)[Southbound])
#at(164, 462, line(length: 32pt, stroke: orange + 3pt))
#at(220, 458, text(size: 12pt)[Northbound])
#at(304, 462, line(length: 32pt, stroke: cyan + 3pt))

#at(376, 0, image("atlantic.svg", width: 380pt))
@route@
#at(641, 201, text(weight: 700, size: 17pt)[Day @day@])
#at(432, 235, text(size: 12pt, weight: 550)[Equator])
#at(453, 281, text(size: 11pt, weight: 600, tracking: 1pt)[SOUTH])
#at(446, 296, text(size: 11pt, weight: 600, tracking: 1pt)[AMERICA])
#at(657, 164, text(size: 11pt, weight: 600, tracking: 1pt)[AFRICA])
#at(457, 124, text(font: serif, size: 15pt, style: "italic", fill: white)[North])
#at(451, 141, text(font: serif, size: 15pt, style: "italic", fill: white)[Atlantic])
#at(639, 383, text(font: serif, size: 15pt, style: "italic", fill: white)[South Atlantic])
#at(588, 453, text(font: serif, size: 15pt, style: "italic", fill: white)[Weddell Sea])
]=]

local function report(route)
   local fixes, turn, crossing = route.fixes, route.turn, route.crossings[1]
   local function point(fix)
      local x, y = route.project(fix)
      return string.format('(%.8fpt, %.8fpt)', 376 + x, y)
   end
   local function leg(first, last, color)
      local path = { 'curve.move(' .. point(fixes[first]) .. ')' }
      for i = first + 1, last do table.insert(path, 'curve.line(' .. point(fixes[i]) .. ')') end
      return `#let leg = ({table.concat(path, ', ')})\n`
         .. '#place(top + left, curve(..leg, stroke: (paint: rgb("0c2831"), thickness: 4.6pt, join: "round")))\n'
         .. `#place(top + left, curve(..leg, stroke: (paint: {color}, thickness: 2.4pt, join: "round")))`
   end
   local function marker(fix, r, color)
      local x, y = route.project(fix)
      return `#at({376 + x - r}, {y - r}, circle(radius: {r}pt, fill: {color}, stroke: 1.5pt + rgb("0c2831")))`
   end
   local source = leaf:gsub('@(%w+)@', {
      north = crossing.before.lat,
      before = crossing.before.day,
      south = math.abs(crossing.after.lat),
      day = string.format('%.1f', crossing.day),
      lon = string.format('%.2f', math.abs(crossing.lon)),
      route = table.concat({
         leg(turn, #fixes, 'cyan'),
         leg(1, turn, 'orange'),
         marker(fixes[1], 4, 'white'),
         marker(fixes[turn], 4, 'white'),
         `#place(top + left, curve(curve.move({point(crossing)}), curve.line((604pt, 226pt)), curve.line((714pt, 226pt)), stroke: white + 0.9pt))`,
         marker(crossing, 5.5, 'orange'),
      }, '\n'),
   })
   return source
end

local function fieldReport()
   local source = report(film.include('takes/route.lua'))
   local coast = film.include('takes/atlantic.lua').svg
   local pdf = G.join(S.SCRATCH_DIR, 'paper', h.hash(source .. coast), 'Arctic tern 4172.pdf')
   if not h.exists(pdf) then
      local dir = h.temp('tern-paper-')
      h.write(dir .. '/atlantic.svg', coast)
      h.write(dir .. '/paper.typ', source)
      local fonts = G.join(G.ROOT, 'lib', 'theme-geist', 'fonts')
      local bytes = h.run({ 'typst', 'compile', '--format', 'pdf', '--font-path', fonts, dir .. '/paper.typ', '-' })
      h.write(pdf, bytes)
   end
   return pdf
end

local function readPaper(file, open)
   local t = G.take('paper', { size = S.DESK })
   local stage = 'mkdir papers && cp ' .. G.shell(file) .. ' papers/ && clear'
   t:before(
      S.desk('committed'),
      'run ' .. G.quote(stage) .. ' done',
      'ready',
      'run ' .. G.quote("sed -n '1p;28,35p' data/tracks.csv") .. ' done',
      'ready',
      'files show',
      'files wait',
      'files expand data papers src',
      'files wait',
      'files select papers',
      'move 710 22',
      'wait 600'
   )
   t:key(0.5, 'ArrowDown'):cue(0.5, 'tick')
   t:key(open, 'Alt+Meta+Enter'):sync(open, 'file wait', 'wait 350'):cue(open, 'enter')
   t:track('tree', '.ft-row', 'all'):track('row', '.ft-row[data-ext=pdf]'):track('page', '.ed-pdf-canvas')
   return t:finish(4)
end

return { take = function() return readPaper(fieldReport(), 1) end, readPaper = readPaper }
