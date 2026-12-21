-- Each recorder has its own Tern, checkout, HOME, model and terminal write log.
-- The login shell lives in the pane. Outside it we only talk to Tern via ctl.
local h = film.host
local G = film.include('grid.lua')
local S = film.include('story.lua')
local M = film.include('model.lua')
local Rig = {}
Rig.__index = Rig

local config = [[startup:
  setupWizard: false
  checkUpdate: false
spelling:
  typoDetection: false
  autocomplete: "off"
composer:
  predictions: false
shellMinimizer:
  enabled: false
statusLine:
  segmentOptions:
    path:
      abbreviate: true
      stripWorkPrefix: false
disabledProviders: [ollama, llama.cpp, apple, lm-studio]
]]

-- Only push is a prop. Status and history are the checkout's own; nothing
-- leaves this machine when the agent runs the second turn.
local function gitProp(dir)
   local heads = G.git(S.SOURCES .. '/committed/sterna', 'log', '-2', '--reverse', '--format=%h')
   local old, new = heads:match('^(%x+)\n(%x+)')
   assert(new, 'missing the two commits of the push')
   local path = dir .. '/bin/git'
   h.write(path, table.concat({
      '#!/bin/sh',
      `if [ "$1" != push ]; then exec {G.shell(h.which('git'))} "$@"; fi`,
      'sleep 0.4', "cat >&2 <<'EOF'", M.packed,
      'Counting objects: 100% (9/9), done.', 'Writing objects: 100% (5/5), done.', 'EOF',
      'sleep 0.8', "cat >&2 <<'EOF'", M.landed,
      `   {old}..{new}  main -> main`, ' * [new tag]         v0.3.0 -> v0.3.0', 'EOF', '',
   }, '\n'))
   h.executable(path)
end

local function paneEnv(home, dir)
   local env = {
      HOME = home, ZDOTDIR = home, TERN_CONFIG_DIR = dir .. '/tern',
      SHELL = '/bin/zsh', LANG = 'en_US.UTF-8', TMPDIR = dir,
      PATH = h.env('PATH'), USER = h.env('USER'), LOGNAME = h.env('LOGNAME'),
   }
   return env
end

-- Resolve before changing directories. Also accept an omp command with flags.
function Rig.command(omp)
   local exe = h.which(omp)
   if exe then return G.shell(exe) end
   local args = {}
   for word in omp:gmatch('%S+') do
      if #args == 0 then word = assert(h.which(word), `cannot find {word} on PATH`) end
      table.insert(args, G.shell(word))
   end
   assert(#args > 0, 'missing omp command')
   return table.concat(args, ' ')
end

function Rig:ctl(command)
   local reply = h.run({ self.bin, 'ctl', '--control', self.control, command })
   if reply:find('"ok":false', 1, true) then error(`ctl {command}: {reply}`) end
end

local function start(rig, look)
   local dir, home = rig.dir, rig.home
   h.mkdir(dir .. '/tern')
   h.write(home .. '/.zshrc', '')
   h.write(home .. '/.omp/agent/config.yml', config)
   S.sterna(rig.cwd, 'broken')
   if not rig.tui then
      gitProp(dir)
      rig.model, rig.finished = M.start()
   end
   M.install(home, rig.model and rig.model.port or 9)
   local env = paneEnv(home, dir)
   rig.child = h.start({ rig.bin, 'serve', '--control', rig.control, '--out', dir .. '/shots', '--dir', home }, {
      cwd = G.ROOT .. '/app/tern', env = env, clear = true,
   })
   local deadline = h.now() + 30000
   while not h.exists(rig.control) do
      assert(not rig.child:status(), 'recording Tern exited before binding its control socket')
      assert(h.now() < deadline, 'recording Tern never opened its control socket')
      h.sleep(50)
   end
   rig:ctl('ready')
   rig:ctl(`size {S.DESK[1]} {S.DESK[2]}`)
   for _, command in ipairs(look or {}) do rig:ctl(command) end

   -- Keep the terminal identity from the pane, not a login's credentials,
   -- extension paths, agent settings or auth sockets.
   local launch = {
      'cd ' .. G.shell(rig.cwd) .. ' && clear && env -i',
      'TERM="$TERM" TERM_PROGRAM="$TERM_PROGRAM" TERM_PROGRAM_VERSION="$TERM_PROGRAM_VERSION" COLORTERM="$COLORTERM"',
   }
   -- Keep PWD and HOME under the same spelling of a symlinked temp root.
   env.PWD = rig.cwd
   env.PI_TUI_NATIVE = rig.tui and '0' or '1'
   env.PI_EDIT_VARIANT = 'sloppy'
   if not rig.tui then env.PATH = S.BIN .. ':' .. dir .. '/bin:' .. env.PATH end
   for key, value in pairs(env) do table.insert(launch, key .. '=' .. G.shell(value)) end
   rig.launch = table.concat(launch, ' ') .. ' PI_TUI_WRITE_LOG='
   rig.flags = rig.commandLine .. ' --model ' .. M.id
      .. ' --offline --no-lsp --no-extensions --no-skills --no-rules --no-context-files --no-tools --tools bash,read,edit'
end

function Rig.capture(tools, look, drive)
   local dir = h.temp('turn')
   local home = dir .. '/home'
   local rig = setmetatable({
      bin = tools.bin, commandLine = Rig.command(tools.omp), dir = dir, home = home,
      cwd = home .. '/src/sterna', control = dir .. '/ctl', tui = look ~= nil,
   }, Rig)
   local ok, result = pcall(function()
      start(rig, look)
      return drive(rig)
   end)
   if rig.child then
      if h.exists(rig.control) then pcall(rig.ctl, rig, 'quit') end
      rig.child:stop()
   end
   if rig.model then rig.model:close() end
   if not ok then error(result, 0) end
   return result
end

-- Both the snapshot property and a later text operation can set the tip.
local function tipIn(node)
   if type(node) ~= 'table' then return nil end
   if node.role == 'omp.welcome.tip-text' then
      if type(node.text) == 'string' then return node.text end
      if node.spans then
         local parts = {}
         for i, span in ipairs(node.spans) do parts[i] = span.t end
         return table.concat(parts)
      end
   end
   if node[1] == 'text' and node[3] == 'replace' and node[2]:find('/tip/', 1, true) then return node[4] end
   local tip
   for _, child in pairs(node) do
      if type(child) == 'table' then tip = tipIn(child) or tip end
   end
   return tip
end

function Rig.tip(line, body)
   if line:find('omp.welcome.tip-text', 1, true) or line:find('/tip/', 1, true) then return tipIn(body) end
   return nil
end

function Rig.frame(body)
   return `{body.sf}#{body.s}`
end

-- Parse one APC payload after tsp;. Parameters end at the first non-parameter
-- segment. Chunk boundaries are byte offsets, not necessarily UTF-8 boundaries.
function Rig:message(message)
   local semi = message:find(';', 1, true) or #message + 1
   local verb, params, pos = message:sub(1, semi - 1), {}, semi + 1
   while true do
      semi = message:find(';', pos, true)
      if not semi then break end
      local key, value = message:sub(pos, semi - 1):match('^([%w_%-]+)=([!-:<-~]*)$')
      if not key then break end
      params[key], pos = value, semi + 1
   end
   local raw = message:sub(pos)
   local id, more = params.c, params.m
   params.c, params.m = nil, nil
   if id then
      local parts = self.chunks[id] or {}
      table.insert(parts, raw)
      if more == '1' then
         self.chunks[id] = parts
         return
      end
      self.chunks[id], raw = nil, table.concat(parts)
   end
   -- Keep the original JSON bytes, including empty arrays and integer fields.
   -- Blobs (and non-JSON payloads) are strings in the recording.
   local ok, body = false, nil
   if verb ~= 'b' then ok, body = pcall(h.decode, raw) end
   if not ok then raw = h.json(raw) end
   if verb == 'f' then
      self.last = Rig.frame(body)
      self.tip = Rig.tip(raw, body) or self.tip
      if raw:find('statusLineGitClean', 1, true) then self.clean = true end
      if raw:find('"role":"omp.turn.usage"', 1, true) then self.usage = #self.lines + 1 end
   end
   table.insert(self.lines, string.format('{"t":%d,"dir":"out","verb":%s,"params":%s,"body":%s}',
      math.floor(h.now()), h.json(verb), h.json(params), raw))
end

function Rig:drain()
   if not h.exists(self.log) or h.size(self.log) <= self.offset then return end
   local fresh = h.read(self.log, self.offset)
   self.offset += #fresh
   if self.tui then
      table.insert(self.lines, fresh)
      return
   end
   local bytes, pos = self.pending .. fresh, 1
   while true do
      local first = bytes:find('\27_', pos, true)
      if not first then
         self.pending = bytes:sub(-1) == '\27' and '\27' or ''
         break
      end
      local last = bytes:find('\27\\', first + 2, true)
      if not last then
         self.pending = bytes:sub(first)
         break
      end
      if bytes:sub(first + 2, first + 5) == 'tsp;' then self:message(bytes:sub(first + 6, last - 1)) end
      pos = last + 2
   end
end

function Rig:launchOmp(attempt)
   self.log, self.done = self.dir .. '/out' .. attempt, self.dir .. '/exit' .. attempt
   self.lines, self.chunks, self.pending, self.offset = {}, {}, '', 0
   self.last, self.tip, self.clean, self.usage = nil, nil, false, 0
   local command = self.launch .. G.shell(self.log) .. ' ' .. self.flags .. '; echo $? >' .. G.shell(self.done)
   self:ctl('run ' .. G.quote(command))
end

-- Timed SSE writes run alongside this loop. Keep draining while the model
-- speaks, or its entire answer would land on a single frame of the film.
function Rig:waitFor(what, ready, quiet)
   local deadline, since, size = h.now() + 60000, h.now(), #self.lines
   repeat
      self:drain()
      if #self.lines ~= size then size, since = #self.lines, h.now() end
      local exited = h.exists(self.done)
      if ready() and h.now() - since >= (quiet or 0) then return end
      if exited then error(`omp exited while waiting for {what}: {h.read(self.done)}`) end
      if self.model then self.model:pump(20) else h.sleep(40) end
   until h.now() >= deadline
   error(`timed out waiting for {what} ({self.offset} bytes from omp)`)
end

function Rig:quitOmp()
   -- A very early Ctrl+D can precede omp's input loop. Wait for the shell's
   -- completion marker rather than mistaking a redraw for an exit.
   local nextKey = 0
   self:waitFor('omp to quit', function()
      if h.exists(self.done) then return true end
      if h.now() >= nextKey then
         self:ctl('key Control+d')
         nextKey = h.now() + 3000
      end
      return false
   end)
   self:ctl('finished')
end

return Rig
