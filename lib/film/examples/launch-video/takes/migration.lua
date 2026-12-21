-- Each stem represents a single fix. The notebook supplies the day labels when its cells run.
local NORTH, SOUTH = '#4ad4c1', '#ff9451'
local INK, MUTED = '#f6f6f6', '#b5b5ba'
local LEFT, RIGHT, EQUATOR = 52, 844, 146

local function strip(route)
   local fixes = route.fixes
   local last = fixes[#fixes].day
   local function x(day) return LEFT + (RIGHT - LEFT) * day / last end
   local function y(lat) return EQUATOR - 1.8 * lat end
   local parts = { '<svg xmlns="http://www.w3.org/2000/svg" width="864" height="326" font-family="Geist">' }
   local function add(s) table.insert(parts, s) end
   local function text(px, py, value, size, color, anchor, weight)
      add(`<text x="{px}" y="{py}" text-anchor="{anchor or 'middle'}" font-size="{size or 14}" font-weight="{weight or 450}" fill="{color or MUTED}">{value}</text>`)
   end

   for lat = 60, -60, -30 do
      local name = math.abs(lat) .. '°' .. (lat > 0 and 'N' or lat < 0 and 'S' or '')
      text(LEFT - 12, y(lat) + 5, name, 14, MUTED, 'end')
      local alpha = lat == 0 and 0.48 or 0.12
      add(`<path d="M{LEFT} {y(lat)}H{RIGHT}" stroke="{INK}" opacity="{alpha}"/>`)
   end
   for day = 0, last, 30 do
      text(x(day), 312, day == 0 and 'Day {start}' or day)
      add(`<path d="M{x(day)} 282v7" stroke="{MUTED}"/>`)
   end
   for _, fix in ipairs(fixes) do
      local px, py = x(fix.day), y(fix.lat)
      local color = fix.lat > 0 and NORTH or SOUTH
      add(`<path d="M{px} {EQUATOR}V{py}" stroke-width="3.1" stroke="{color}" opacity=".61"/>`)
      add(`<circle cx="{px}" cy="{py}" r="2" fill="{color}"/>`)
   end
   for i, crossing in ipairs(route.crossings) do
      local southbound = crossing.after.lat < 0
      local color = southbound and SOUTH or NORTH
      local anchor = southbound and 'start' or 'end'
      local px = x(crossing.day)
      local label = px + (southbound and 16 or -16)
      add(`<circle cx="{px}" cy="{EQUATOR}" r="7" stroke="{INK}" stroke-width="2" fill="#161616"/>`)
      add(`<path d="M{px} {EQUATOR - 12}V38" stroke="{MUTED}" stroke-dasharray="3 4"/>`)
      text(label, 51, southbound and 'Southbound' or 'Northbound', 18, color, anchor, 550)
      text(label, 97, 'Day {crossings[' .. (i - 1) .. ']:.1f}', 40, INK, anchor, 600)
   end
   add('</svg>')
   return table.concat(parts)
end

return { strip = strip }
