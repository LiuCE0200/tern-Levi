-- Record the real agent twice, in cells at its welcome and in Tern through
-- both turns. A replay advances the latter on the score, not the machine's clock.
local h = film.host
local G = film.include('grid.lua')
local S = film.include('story.lua')
local M = film.include('model.lua')
local Rig = film.include('rig.lua')
local T = {
   UNFOLD = { 'palette "Fold work"', 'key Enter' },
   INTRO = {
      [[carly tool lua {"code":"cx.settings:set_many({welcome_intro = 'DotMatrix'}); return cx.settings:get('welcome_intro')"}]],
      'carly ok',
   },
   TUI = G.OUT .. '/tui.jsonl',
}
local blank = G.OUT .. '/blank.jsonl'
local session = { fixed = G.OUT .. '/turn-fixed.jsonl', shipped = G.OUT .. '/turn.jsonl' }
local tip = 'Turn on `/advisor`'
local tries = 400
local step = 1000 / G.FPS / G.BEAT

-- Use the same idle welcome in the two recordings. omp picks a tip at random
-- at startup. Each start gets a separate log, so rejected welcomes never play.
local function drive(rig)
   for attempt = 1, tries do
      rig:launchOmp(attempt)
      rig:waitFor('the native welcome', function() return rig.last and rig.clean end, 400)
      if attempt == tries or (rig.tip and rig.tip:sub(1, #tip) == tip) then break end
      rig:quitOmp()
   end
   local marks = {}
   local function ask(label, text)
      marks[label .. '.0'] = rig.last
      local keys = 0
      for _, code in utf8.codes(text) do
         local before = rig.last
         rig:ctl('type ' .. G.quote(utf8.char(code)))
         rig:waitFor('a composer frame', function() return rig.last ~= before end, 200)
         keys += 1
         marks[`{label}.{keys}`] = rig.last
      end
      local before, committed = #rig.lines, false
      local crossing = rig.cwd .. '/src/crossing.rs'
      rig:ctl('key Enter')
      rig:waitFor('the answer to ' .. text, function()
         -- Commit as soon as the edit lands, before omp next reads the tree.
         -- On the phone the branch must already be clean for the second turn.
         if label == 'prompt' and not committed and rig.finished(text, 3) and h.read(crossing):find(S.FIX[2], 1, true) then
            S.commitFix(rig.cwd)
            committed = true
         end
         return rig.finished(text) and rig.usage > before and (committed or label == 'ship')
      end, 1500)
   end
   ask('prompt', M.prompt)
   ask('ship', M.ship)
   local recording = { lines = rig.lines, marks = marks }
   rig:quitOmp()
   return recording
end

local function tui(rig, words)
   local attempt = 0
   while true do
      attempt += 1
      rig:launchOmp(attempt)
      local text, size = '', 0
      rig:waitFor('the TUI status line', function()
         if size ~= #rig.lines then text, size = table.concat(rig.lines), #rig.lines end
         return text:find(M.name, 1, true)
      end, 400)
      -- The two welcomes spell key names differently. Match the tip's words.
      local matches = 0
      for _, word in ipairs(words) do
         if text:find(word, 1, true) then matches += 1 end
      end
      if matches >= 0.8 * #words or (attempt >= tries and not text:find('nerdfont', 1, true)) then
         rig:waitFor('the TUI to settle', function() return true end, 2000)
         -- In the terminal, a line feed returns the carriage too.
         local printed = table.concat(rig.lines):gsub('\r?\n', '\r\n')
         rig:quitOmp()
         return h.json({ t = 0, dir = 'out', verb = 'pty', body = printed }) .. '\n'
      end
      rig:quitOmp()
   end
end

-- Named moments in order. A streamed card may start on the same frame as the
-- preceding one; its end is just before the next card begins.
local said = { { 'sent', '"role":"omp.user"' }, { 'bash1', '"role":"omp.tool.bash"' } }
for i, test in ipairs(S.TESTS) do table.insert(said, { `red.{i}`, `test {test} ... ` }) end
for _, pair in ipairs({
   { 'thinking', '"role":"omp.thinking.live"' }, { 'read', '"role":"omp.tool.read"' },
   { 'explain', '"k":"md"' }, { 'figure', '<svg xmlns' }, { 'equation', '$$' },
   { 'edit', '"role":"omp.tool.edit"' }, { 'bash2', '"role":"omp.tool.bash"' }, { 'built', 'running 6 tests' },
}) do table.insert(said, pair) end
for i, test in ipairs(S.TESTS) do table.insert(said, { `green.{i}`, `test {test} ... ok` }) end
for _, pair in ipairs({
   { 'answer', '"k":"md"' }, { 'answered', '"role":"omp.turn.usage"' },
   { 'asked', '"role":"omp.user"' }, { 'push', '"role":"omp.tool.bash"' },
   { 'packed', M.packed }, { 'landed', M.landed }, { 'saying', '"k":"md"' }, { 'said', '"role":"omp.turn.usage"' },
}) do table.insert(said, pair) end
local before = {
   failed = 'thinking', thought = 'read', seen = 'explain', worded = 'figure', drawn = 'equation',
   explained = 'edit', edited = 'bash2', passed = 'answer', pushed = 'saying',
}

-- Keep the output messages up to and including a surface-play mark.
function T.cutAt(text, frame)
   local out = {}
   for line in text:gmatch('[^\r\n]+') do
      local record = h.decode(line)
      if record.dir == 'out' then
         table.insert(out, line)
         if record.verb == 'f' and Rig.frame(record.body) == frame then return out end
      end
   end
   error(`no frame {frame} in the recording`)
end

local function cut(lines, marks)
   local frames, names, rows, moments = {}, {}, {}, {}
   local welcome, version
   for row, line in ipairs(lines) do
      local record = h.decode(line)
      local body = record.body
      if record.verb == 'q' and body.q == 'hello' then version = body.ver end
      if record.verb == 'f' then
         local name = Rig.frame(body)
         assert(not names[name], `duplicate agent frame {name}`)
         assert(not line:find('statusLineGitDirty', 1, true), 'omp read the edit before it was committed')
         table.insert(frames, { name = name, at = record.t })
         names[name], rows[#frames] = #frames, row
         if not names[marks['prompt.0']] or name == marks['prompt.0'] then
            welcome = Rig.tip(line, body) or welcome
         end
      end
   end
   assert(welcome and #welcome > 0, 'missing agent welcome tip')
   assert(version and #version > 0, 'missing omp version in hello')
   for label, text in pairs({ prompt = M.prompt, ship = M.ship }) do
      for i = 0, utf8.len(text) do
         local key = `{label}.{i}`
         moments[key] = assert(names[marks[key]], `missing agent frame {key}`)
      end
   end
   local at = 1
   for _, pair in ipairs(said) do
      local moment, needle = pair[1], pair[2]
      while rows[at] and not lines[rows[at]]:find(needle, 1, true) do at += 1 end
      assert(rows[at], `the agent never showed {moment} ({needle})`)
      moments[moment] = at
   end
   for moment, nextMoment in pairs(before) do
      moments[moment] = moments[nextMoment] - 1
      assert(moments[moment] > 0, `missing agent frame {moment}`)
   end
   -- Played whole, the kept recording leaves the session open, never exiting.
   for i = #frames, moments.said + 1, -1 do frames[i] = nil end
   local turn = { file = session.shipped, tip = welcome, version = version, frames = frames, moments = moments }
   return turn, rows[moments['ship.0']], rows[moments.said]
end

-- Fingerprint the Lua recipe itself, not transient homes, ports or table order.
-- The sidecar is published last, and covers both cuts as well as the key marks.
local recipe = {}
for _, file in ipairs({ 'turn.lua', 'rig.lua', 'model.lua', 'story.lua' }) do
   table.insert(recipe, h.hash(h.read(film.root .. '/' .. file)))
end
local function keyFor(tools, extra)
   return h.hash(h.json({ recipe, tools.omp, S.DESK, extra }))
end

local function kept(path, key)
   if h.exists(path) then
      local ok, value = pcall(h.decode, h.read(path))
      if ok and type(value) == 'table' and value.key == key then return value end
   end
   return nil
end

-- Many takes share one session. Even with --record each script is driven at
-- most once per invocation, and the same frames back every take.
local native, cells
function T.turn(tools)
   local key = keyFor(tools, 'native')
   if native and native.key == key and (native.fresh or not tools.record) then return native.turn end
   local sidecar = G.OUT .. '/turn.json'
   local cached = not tools.record and kept(sidecar, key)
   if cached and h.exists(blank) and h.size(blank) == 0 and h.exists(session.fixed) and h.exists(session.shipped) then
      local text = h.read(session.shipped)
      if h.hash(text) == cached.digest and h.hash(h.read(session.fixed)) == cached.fixed then
         local lines = string.split(text, '\n')
         if lines[#lines] == '' then table.remove(lines) end
         local turn = cut(lines, cached.marks)
         turn.digest = cached.digest
         native = { key = key, turn = turn }
         return turn
      end
   end
   h.log('recording the agent')
   local recording = Rig.capture(tools, nil, drive)
   local turn, fixedEnd, shippedEnd = cut(recording.lines, recording.marks)
   local fixed = table.concat(recording.lines, '\n', 1, fixedEnd) .. '\n'
   local shipped = table.concat(recording.lines, '\n', 1, shippedEnd) .. '\n'
   turn.digest = h.hash(shipped)
   h.write(blank, '')
   h.write(session.fixed, fixed)
   h.write(session.shipped, shipped)
   h.write(sidecar, h.json({ key = key, marks = recording.marks, digest = turn.digest, fixed = h.hash(fixed) }))
   native = { key = key, fresh = true, turn = turn }
   return turn
end

local function shown(file, digest)
   return { '# ' .. digest, 'surface-play ' .. G.quote(file) }
end

function T.staged(after)
   local file = assert(session[after], `unknown agent stage {after}`)
   return G.concat(T.UNFOLD, shown(file, h.hash(h.read(file))))
end

function T.welcome(tools, turn)
   local look = { 'appearance dark' }
   for _, command in ipairs(S.desk('broken')) do
      if not command:match('^run ') then table.insert(look, command) end
   end
   local key = keyFor(tools, { look, turn.tip, turn.version })
   if cells and cells.key == key and (cells.fresh or not tools.record) then return shown(T.TUI, cells.digest) end
   local sidecar = G.OUT .. '/tui.json'
   local cached = not tools.record and kept(sidecar, key)
   if cached and h.exists(T.TUI) and h.hash(h.read(T.TUI)) == cached.digest then
      cells = cached
   else
      h.log('recording the TUI')
      local words = {}
      for word in turn.tip:gmatch('%a%a%a%a+') do table.insert(words, word) end
      local text = Rig.capture(tools, look, function(rig) return tui(rig, words) end)
      cells = { key = key, digest = h.hash(text) }
      h.write(T.TUI, text)
      h.write(sidecar, h.json(cells))
      cells.fresh = true
   end
   return shown(T.TUI, cells.digest)
end

-- Replay advances only. surface-play's `from` is exclusive, `until` inclusive.
local Replay = {}
Replay.__index = Replay
function T.replay(take, turn)
   take:before('# ' .. turn.digest)
   return setmetatable({ take = take, turn = turn, at = 0 }, Replay)
end

local function play(self, to)
   local frames = self.turn.frames
   local from = self.at == 0 and '' or ' from ' .. frames[self.at].name
   self.at = to
   return 'surface-play ' .. G.quote(self.turn.file) .. from .. ' until ' .. frames[to].name
end

local function feed(self, beat, to)
   -- Half a filmed frame early, with everything due at once and no settling
   -- off the grid. The frame taken on the beat then includes the new state.
   if to > self.at then self.take:at(math.max(beat - step / 2, 0), play(self, to) .. ' paced 1e300') end
end

function Replay:shown(moment)
   self.take:before(play(self, self.turn.moments[moment]))
   return self
end

function Replay:open(beat, moment)
   self.take:before('surface-play ' .. G.quote(blank)):at(beat, play(self, self.turn.moments[moment]) .. ' paced')
   return self
end

function Replay:jump(beat, moment)
   feed(self, beat, self.turn.moments[moment])
   return self
end

function Replay:type(beat, label, per)
   per = per or 8
   local keys = 0
   while self.turn.moments[`{label}.{keys + 1}`] do
      local at = beat + keys / per
      keys += 1
      self:jump(at, `{label}.{keys}`)
      if at * 4 % 1 == 0 then self.take:cue(at, 'tap') end
   end
   return beat + keys / per
end

function Replay:stream(start, finish, moment)
   local frames = self.turn.frames
   local first, last = self.at + 1, self.turn.moments[moment]
   if last < first then return self end
   local span = frames[last].at - frames[first].at
   local function due(i)
      local beat = span > 0 and start + (frames[i].at - frames[first].at) / span * (finish - start) or finish
      return math.floor(beat / step + 0.5)
   end
   -- Coalesce adjacent TSP frames landing on the same filmed frame.
   local frame = due(first)
   for i = first + 1, last do
      local nextFrame = due(i)
      if nextFrame ~= frame then feed(self, frame * step, i - 1) end
      frame = nextFrame
   end
   feed(self, frame * step, last)
   return self
end

return T
