-- One beat each of the same welcome, dressed as Tern's other agents.
local G = film.include('grid.lua')
local S = film.include('story.lua')
local T = film.include('turn.lua')
local h = film.host

local messages = h.read(G.join(G.ROOT, 'app/tern-acpchat/locales/messages.toml'))
local english = messages:match('%[welcome%.tip%]\r?\nen = ("[^\r\n]*")')
assert(english, 'tern-acpchat has no welcome.tip')
local TIP = h.decode(english)

local function dress(node, name, logo)
   local role = node.p and node.p.role
   if role == 'omp.welcome.logo' then
      -- A role-bearing logo would be hidden behind omp's dot-matrix intro.
      node.p = { blob = logo, alt = name, w = 52, h = 45 }
   elseif role == 'omp.welcome.wordmark' then
      -- Let the wordmark wrap so Antigravity's descenders fit.
      node.p = { role = role, spans = { { t = name, s = 'strong' } } }
   elseif role == 'omp.welcome.tip-text' then
      node.p.text = TIP
   end
   if node.c then
      for i = #node.c, 1, -1 do
         local child = node.c[i]
         if child.p and child.p.role == 'omp.welcome.version' then
            table.remove(node.c, i)
         else
            dress(child, name, logo)
         end
      end
   end
end

local function dressed(session, id, name, icon)
   local svg = h.read(G.join(G.ROOT, 'app/tern-icons/svg', icon))
   local logo = h.sha256(svg)
   local frame = session.frames[session.moments['prompt.0']]
   local lines = T.cutAt(h.read(session.file), frame.name)
   local firstFrame
   for i, line in ipairs(lines) do
      local message = h.decode(line)
      if message.verb == 'f' and message.body.ops then
         firstFrame = firstFrame or i
         for _, op in ipairs(message.body.ops) do
            if op[1] == 'add' then
               dress(op[5], name, logo)
            elseif op[1] == 'text' and string.find(op[2], '/tip/', 1, true) and op[3] == 'replace' then
               -- omp sets the tip again as the welcome settles.
               op[4] = TIP
            end
         end
         lines[i] = h.json(message)
      end
   end
   -- Supply the image before the first frame that may reference it.
   table.insert(lines, firstFrame, h.json({
      dir = 'out', verb = 'b', params = { id = logo, mime = 'image/svg+xml' }, body = h.base64(svg),
   }))
   local file = G.join(G.OUT, `lockup-{id}.jsonl`)
   local text = table.concat(lines, '\n') .. '\n'
   if not h.exists(file) or h.read(file) ~= text then
      h.write(file, text)
   end
   return file, h.hash(text)
end

local function lockup(id, name, icon)
   return function(tools)
      local file, digest = dressed(T.turn(tools), id, name, icon)
      local shot = G.take(id, { size = S.DESK })
      shot:before(S.desk('broken'), T.INTRO, '# ' .. digest, 'surface-play ' .. G.quote(file), 'wait 4000')
         :track('lockup', '[data-role="omp.welcome.lockup"]')
         :track('logo', '[data-role="omp.welcome.lockup"] > .sf-image')
         :track('wordmark', '[data-role="omp.welcome.wordmark"]')
      return shot:finish(1)
   end
end

return {
   claude = lockup('claude', 'Claude Code', 'app-claude.svg'),
   codex = lockup('codex', 'Codex', 'app-codex.svg'),
   antigravity = lockup('antigravity', 'Antigravity', 'provider-google-antigravity.svg'),
}
