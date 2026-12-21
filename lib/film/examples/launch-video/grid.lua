-- The editor and the actors share a clock. A shot adds beat arguments and
-- a percussion part to film's ordinary take builder, not another scenario clock.
local h = film.host
local G = { BPM = 120, FPS = 60 }
G.BEAT = 60000 / G.BPM
local D = film.include('direction.lua')
G.ROOT, G.OUT = D.ROOT, D.OUT

function G.join(...)
   return table.concat({...}, '/')
end

function G.quote(text)
   return '"' .. text:gsub('[\\"]', '\\%0'):gsub('\n', '\\n') .. '"'
end

function G.shell(text)
   return "'" .. text:gsub("'", "'\\''") .. "'"
end

-- Only the story's private repositories. Keep the user's Git settings,
-- hooks and index out of the generated history.
function G.git(dir, ...)
   local out = h.run({'git', ...}, {
      cwd = dir, clear = true,
      env = {PATH = h.env('PATH'), HOME = dir, GIT_CONFIG_NOSYSTEM = '1'},
   })
   return out
end

function G.concat(...)
   local list = {}
   for i = 1, select('#', ...) do
      local part = select(i, ...)
      if type(part) == 'table' then
         table.move(part, 1, #part, #list + 1, list)
      else
         table.insert(list, part)
      end
   end
   return list
end

function G.ease(t)
   return if t < 0.5 then 4 * t ^ 3 else 1 - (-2 * t + 2) ^ 3 / 2
end

local Shot = {}
Shot.__index = Shot

function G.take(name, options)
   local opts = options or {}
   local size = opts.size or {1040, 660}
   local source = film():take(name, {
      width = size[1], height = size[2], scale = opts.scale or 4,
      radius = opts.radius or 10, dark = true, env = opts.env,
   })
   return setmetatable({source = source}, Shot)
end

function Shot:before(...)
   for _, command in ipairs(G.concat(...)) do self.source:before(command) end
   return self
end

function Shot:at(beat, ...)
   local source = self.source:at(beat)
   for _, command in ipairs(G.concat(...)) do source:run(command) end
   return self
end

function Shot:sync(beat, ...)
   local source = self.source:at(beat)
   for _, command in ipairs(G.concat(...)) do source:sync(command) end
   return self
end

function Shot:key(beat, key)
   self.source:at(beat):key(key)
   return self
end

function Shot:type(beat, text, per)
   per = per or 8
   self.source:at(beat):type(text, per)
   local count = utf8.len(text)
   for i = 0, count - 1 do
      local at = beat + i / per
      if at * 4 % 1 == 0 then self:cue(at, 'tap') end
   end
   return beat + count / per
end

function Shot:cue(beat, kind, options)
   self.source:at(beat):cue(kind, options)
   return self
end

function Shot:track(name, selector, pick)
   self.source:track(name, selector, pick or 'first')
   return self
end

function Shot:inlay(track, file, from, fit)
   self.source.inlays = self.source.inlays or {}
   local frame = fit or {}
   frame.track, frame.file, frame.from = track, file, from
   table.insert(self.source.inlays, frame)
   return self
end

-- A pace ends before its successor begins, and both precede commands on
-- that beat. Tern's timeline keeps insertion order for simultaneous events.
function Shot:pace(first, last, rate)
   self.starts = self.starts or {}
   self.stops = self.stops or {}
   table.insert(self.starts, {at = first, speed = rate})
   table.insert(self.stops, {at = last, speed = 1})
   return self
end

function Shot:finish(beat)
   self.source:finish(beat)
   return self
end

function Shot:build(revision)
   local t = self.source
   if self.starts then t.events = G.concat(self.stops, self.starts, t.events or {}) end
   t.revision = revision
   return t
end

return G
