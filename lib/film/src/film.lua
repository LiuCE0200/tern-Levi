-- Every method writes ordinary project data. Raw takes and keyframes can be
-- mixed with the builder; the host serializes only the table entries.
local Project, Take = {}, {}
local clocks = setmetatable({}, { __mode = 'k' })
local function push(t, key, value)
    t[key] = t[key] or {}
    table.insert(t[key], value)
    return t
end

local function movie(spec)
    spec = spec or {}
    spec.takes = spec.takes or {}
    return setmetatable(spec, { __index = Project })
end
setmetatable(film, { __call = function(_, spec) return movie(spec) end })

function Project:take(name, source)
    assert(not self.takes[name], 'duplicate take: ' .. name)
    local t = type(source) == 'string' and { source = source } or source or {}
    self.takes[name] = t
    push(self, 'order', name)
    clocks[t] = 0
    return setmetatable(t, { __index = Take })
end
function Project:shot(take, first, last, options)
    local shot = options or {}
    shot.take, shot.from, shot.to = take, first, last
    return push(self, 'shots', shot)
end
function Project:cue(beat, kind, options)
    local cue = options or {}
    cue.beat, cue.kind = beat, kind
    return push(self, 'cues', cue)
end
function Project:export(path)
    self.out = path
    return self
end
function Take:at(beat)
    clocks[self] = beat
    return self
end
function Take:before(...)
    for i = 1, select('#', ...) do push(self, 'setup', select(i, ...)) end
    return self
end
function Take:event(options)
    options.at = options.at or clocks[self]
    return push(self, 'events', options)
end
function Take:run(cmd) return self:event({cmd=cmd}) end
function Take:sync(cmd) return self:event({cmd=cmd, sync=true}) end
function Take:speed(rate) return self:event({speed=rate}) end
function Take:key(key) return self:run('key ' .. key) end
function Take:click(selector) return self:run('click ' .. string.format('%q', selector)) end
function Take:type(text, perBeat)
    local at = clocks[self]
    local i = 0
    for _, code in utf8.codes(text) do
        local char = utf8.char(code)
        self:event({at=at+i/(perBeat or 8), cmd=char == '\n' and 'key Enter' or 'type ' .. string.format('%q',char)})
        i += 1
    end
    return self
end
function Take:drag(points, beats, steps)
    assert(#points > 1, 'a drag needs at least two points')
    local at = clocks[self]
    self:run(string.format('down %g %g', unpack(points[1])))
    steps = steps or math.ceil(beats * 30)
    for i=1,steps do
        local t = i/steps
        local pos = (t*t*(3-2*t))*(#points-1)
        local j = math.min(math.floor(pos)+1,#points-1)
        local a,b = points[j],points[j+1]
        local function lerp(k) return a[k]+(pos-j+1)*(b[k]-a[k]) end
        self:event({at=at+t*beats,cmd=string.format('move %g %g',lerp(1),lerp(2))})
    end
    return self:event({at=at+beats,cmd='up'})
end
function Take:track(name, target, pick)
    self.tracks = self.tracks or {}
    self.tracks[name] = type(target)=='string' and {selector=target,pick=pick} or {box=target}
    return self
end
for _,op in ipairs({'frame','follow','lift','cut','redact'}) do
    Take[op] = function(self,target,options)
        local event = options or {}
        event.direction, event.target = op, target
        return self:event(event)
    end
end
function Take:cue(kind,options)
    local cue = options or {}
    cue.kind, cue.beat = kind, clocks[self]
    return push(self,'cues',cue)
end
function Take:finish(beat)
    self.duration = beat or clocks[self]
    return self
end
function film.showcase(spec)
    if spec.takes and #spec.takes > 0 then
        local sources = spec.takes
        spec.takes = {}
        local result = movie(spec)
        for i,source in ipairs(sources) do result:take(tostring(i),source) end
        return result
    end
    return movie(spec)
end
function film.lift(target, at, duration, height)
    local stop = at + duration
    local rise = math.min(duration/3,0.65)
    return {track=target, height={{at,0},{at+rise,height},{stop-rise,height},{stop,0,'in'}}}
end
