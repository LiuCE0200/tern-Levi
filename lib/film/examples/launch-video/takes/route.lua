-- Every plate works from the same rounded fixes as the checkout, not the underlying route.
local csv = film.include('story.lua').tracks()
local fixes, crossings = {}, {}
local turn = 1

for day, lat, lon in csv:gmatch('\n(%d+),([^,]+),([^\n]+)') do
   local fix = { day = tonumber(day), lat = tonumber(lat), lon = tonumber(lon) }
   local prev = fixes[#fixes]
   table.insert(fixes, fix)
   if fix.lat < fixes[turn].lat then turn = #fixes end
   if prev and prev.lat * fix.lat < 0 then
      local t = prev.lat / (prev.lat - fix.lat)
      table.insert(crossings, {
         before = prev,
         after = fix,
         day = prev.day + (fix.day - prev.day) * t,
         lat = 0,
         lon = prev.lon + (fix.lon - prev.lon) * t,
      })
   end
end

-- The plate is centred at 30° W, with 3.2 units per degree and meridians converging as √cos φ.
local function project(fix)
   return 190 + 3.2 * (fix.lon + 30) * math.sqrt(math.cos(math.rad(fix.lat))), 252 - 3.2 * fix.lat
end

return { csv = csv, fixes = fixes, crossings = crossings, turn = turn, project = project }
