-- Search for equator, ask rust-analyzer about it, and select the agent's fix.
local G = film.include('grid.lua')
local S = film.include('story.lua')
local h = film.host

local QUERY = 'equator'
local FRAMES = G.BEAT * G.FPS / 1000
local GOTO = 'file goto 8:5'
local SELECT = table.create(#S.FIX - 1, 'key Shift+ArrowDown')
table.insert(SELECT, 'key Shift+Meta+ArrowRight')
local CHECKED = 'repeat 150 { grep -qs build-finished ~/src/sterna/target/flycheck0/stdout && break; sleep 0.2 }; sleep 4'

-- The headless home has no rustup toolchain. Give Tern's login shell the pinned one.
local function toolchain()
   local sysroot = h.run({ 'rustc', '--print', 'sysroot' }, { cwd = G.ROOT })
   local bin = G.join(sysroot:match('^%s*(.-)%s*$'), 'bin')
   local dir = G.join(S.SCRATCH_DIR, 'find')
   h.write(G.join(dir, '.zshenv'), `export PATH={G.quote(bin)}:$PATH\n`)
   return { ZDOTDIR = dir }
end

local function take()
   local shot = G.take('find', { size = S.DESK, env = toolchain() })
   shot:before(
      S.desk('fixed'),
      -- Only the language server should see the toolchain, not the prompt.
      'run ' .. G.quote('path=(${path:#*/toolchains/*}) && clear'), 'ready',
      'palette "Toggle Language Server"', 'key Enter', S.tested(false), S.LIST_TESTS,
      'move 700 620', 'wait 6000'
   )
   shot:key(0, 'Shift+Meta+f'):cue(0, 'pop')
   -- Each search settles off camera on the nearest frame. Right collapses its selection.
   for i = 1, #QUERY do
      local beat = 1 + (i - 1) / 4
      shot:sync(math.round(beat * FRAMES) / FRAMES, 'project-search ' .. QUERY:sub(1, i), 'key ArrowRight'):cue(beat, 'tap')
   end
   for beat = 3.5, 5, 0.5 do
      shot:key(beat, 'ArrowDown'):cue(beat, 'tick')
   end
   -- A second tab's shell waits in real time for the server's first cargo check.
   shot:key(6, 'Enter'):cue(6, 'enter')
   shot:sync(6, 'file wait', 'tab new', 'ready', 'run ' .. G.quote(CHECKED) .. ' done', 'tab close', 'wait 600', 'file wait semantic')
   shot:sync(7, 'focus right'):key(7, 'Shift+Meta+Enter'):cue(7.5, 'land')
   -- Keep the editor tab visible while the hover resolves or the card disappears.
   shot:sync(9, 'key Alt+k', 'focus left', 'run "sleep 1" done', 'focus right', 'zoom', 'wait 600'):cue(9, 'pop')
   shot:key(11.5, 'Escape')
   shot:sync(12, GOTO):at(12, SELECT):cue(12, 'tick')
   shot:track('search', '#tn-ps .ps-col')
      :track('query', '#tn-ps .ps-bar')
      :track('hit', '#tn-ps .ps-hit.on, #tn-ps .ps-file.on')
      :track('editor', '.tn-pane.file')
      :track('hover', '.lsp-hover')
   return shot:finish(16)
end

local function staged()
   local source = S.fromFixtures('src/crossing.rs')
   return G.concat(`file open {source} split`, 'file wait', 'zoom', GOTO, SELECT)
end

return { take = take, staged = staged }
