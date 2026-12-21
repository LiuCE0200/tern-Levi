-- The browser block is filmed headless. Its page comes from the same block in a live window.
local h = film.host
local G = film.include('grid.lua')
local S = film.include('story.lua')
local PORT = 4172
local ADDRESS = 'localhost:' .. PORT
local TITLE = 'Crossings · sterna'
local VIEW = '.kit-web-page'
local PAGE = '.tn-pane.web ' .. VIEW
local WIDE = { 'resize-pane left', 'resize-pane left' }
local WIDTH, HEIGHT = 620.13, 572.77
local SCALE, CORNER = 4, 16

local function site()
   local route = film.include('takes/route.lua')
   local crossing = route.crossings[1]
   local function leg(first, last, color)
      local points = table.create(last - first + 1)
      for i = first, last do
         points[i - first + 1] = string.format('%.1f,%.1f', route.project(route.fixes[i]))
      end
      local line = '<polyline points="' .. table.concat(points, ' ') .. '" stroke="'
      return line .. '#0c2831" stroke-width="11"/>' .. line .. color .. '" stroke-width="5.5"/>'
   end
   local map = table.concat({
      [[<svg viewBox="0 0 380 504" role="img" aria-label="Tag 4172's year on a map of the Atlantic">]],
      film.include('takes/atlantic.lua').svg,
      '<g fill="none" stroke-linejoin="round" stroke-linecap="round">',
      leg(route.turn, #route.fixes, '#4ad4c1'),
      leg(1, route.turn, '#ff9451'),
      '</g>',
      string.format('<circle cx="%.1f" cy="%.1f" r="13" fill="#faf9f3" stroke="#0c2831" stroke-width="5"/>', route.project(crossing)),
      '</svg>',
   })
   local html = film.include('takes/guide.lua').html:gsub('@(%w+)@', {
      title = TITLE,
      map = map,
      before = crossing.before.day,
      after = crossing.after.day,
      day = string.format('%.1f', crossing.day),
   })
   return html
end

local function capture(html, bin)
   -- Bind before opening a window. An occupied port must never send us to someone else's page.
   local server = h.serve(PORT, html)
   local dir = h.temp('tern-web-')
   local control, daemon = dir .. '/control.sock', dir .. '/daemon.sock'
   local env = { TERN_DAEMON_SOCKET = daemon, TERN_CONFIG_DIR = dir .. '/config' }
   h.write(env.TERN_CONFIG_DIR .. '/settings.json', h.json({ ui_font_size = 14, shell = '/bin/sh' }))
   local function ctl(command)
      local out, err = h.run({ bin, 'ctl', '--control', control, command }, { env = env, check = false })
      if out == '' then return { ok = false, error = err ~= '' and err or 'no reply' } end
      return h.decode(out)
   end
   local function must(command)
      local reply = ctl(command)
      assert(reply.ok, `browser: the window refused {command:sub(1, 60)}: {reply.error}`)
      return reply
   end
   local function webcall(call)
      return 'webcall ' .. VIEW .. ' ' .. h.json(call)
   end
   local function evaluate(source)
      return webcall({ op = 'eval', ['function'] = source })
   end

   local window = h.start({ bin, dir, '--control', control }, { env = env })
   local function await(done, what)
      for _ = 1, 100 do
         if done() then return end
         assert(window:status() == nil, 'browser: the private window closed before capture')
         h.sleep(100)
      end
      error(`browser: {what} after 10 s`)
   end
   local ok, result = pcall(function()
      await(function() return h.exists(control) end, 'no control socket')
      must(`resize {S.DESK[1]} {S.DESK[2]}`)
      await(function() return ctl('boxes .tn-pane').ok end, 'the window has no pane')
      -- The control channel can accept commands before the session is ready to open a block.
      await(function()
         ctl('browser open ' .. G.quote(ADDRESS))
         return ctl('boxes ' .. VIEW).ok
      end, 'no browser block opened')
      -- A live resize-pane waits for every shell to redraw its prompt. The
      -- plate needs only the native page: resize the window around its box,
      -- leaving the divider at half width and waiting on the layout itself.
      local w, height = S.DESK[1], S.DESK[2]
      local function pageSize()
         local layout = must('boxes ' .. VIEW).layout
         local x, y = layout:match('([%d.]+)×([%d.]+)')
         assert(x and y, `browser: missing page in {layout}`)
         return tonumber(x), tonumber(y)
      end
      local pw, ph = pageSize()
      w += math.round(2 * (WIDTH - pw))
      height += math.round(HEIGHT - ph)
      must(`resize {w} {height}`)
      await(function()
         pw, ph = pageSize()
         return math.abs(pw - WIDTH) <= 0.5 and math.abs(ph - HEIGHT) <= 0.5
      end, `expected a {WIDTH}×{HEIGHT} web page`)
      local ready = evaluate('() => document.readyState + document.title')
      await(function() return ctl(ready).value == 'complete' .. TITLE end, 'the page did not load')
      -- Page pixels are zoomed with the interface; measure that zoom in the native view.
      local inner = must(evaluate('() => innerWidth')).value
      local shot = must(webcall({ op = 'capture', scale = WIDTH * SCALE / inner }))
      return h.unbase64(shot.data)
   end)

   if h.exists(control) then
      h.run({ bin, 'ctl', '--control', control, 'quit' }, { env = env, check = false })
      local deadline = h.now() + 5000
      while window:status() == nil and h.now() < deadline do h.sleep(50) end
   end
   window:stop()
   h.run({ bin, 'daemon', 'stop', '--socket', daemon }, { env = env, check = false })
   server:close()
   if not ok then error(result) end
   return h.round_corner(result, CORNER * SCALE)
end

local function take(tools)
   local html = site()
   local version = h.hash(html)
   local digest = h.hash(h.json({ version, WIDE, S.DESK, WIDTH, HEIGHT, SCALE, CORNER }))
   local picture = G.join(G.OUT, 'browser', digest .. '.png')
   if not h.exists(picture) then h.write(picture, capture(html, tools.bin)) end

   -- Publish the guide into the filmed checkout, keeping the prompt clean.
   local page = G.join(S.SCRATCH_DIR, 'browser', version, 'index.html')
   if not h.exists(page) then h.write(page, html) end
   local publish = 'mkdir -p docs/site && cp ' .. G.shell(page) .. ' docs/site/ && git add docs/site && '
      .. "git -c user.name='Ada Okafor' -c user.email=ada@sterna.dev -c commit.gpgsign=false commit -qm 'Publish the guide'; clear"
   local web = 'webview ' .. G.quote(PAGE)
   local t = G.take('browser', { size = S.DESK, scale = SCALE })
   t:before(S.desk('committed'), 'run ' .. G.quote(publish) .. ' done', 'ready', 'git-read', 'browser open', WIDE, 'browser address', 'wait 600')
   t:type(0.5, ADDRESS, 12)
   t:key(2, 'Enter'):at(2, web .. ' url ' .. G.quote('http://' .. ADDRESS .. '/'), web .. ' loading 0.1'):cue(2, 'enter')
   t:at(2.25, web .. ' loading 0.6')
   t:at(2.5, web .. ' title ' .. G.quote(TITLE), web .. ' loading 1', web .. ' painted'):cue(2.5, 'pop')
   t:track('block', '.tn-pane.web > .tn-body')
      :track('address', '.tn-pane.web .kit-web-field')
      :track('page', PAGE)
      :track('tab', '#tabbar .kit-tab.on')
      :inlay('page', picture, 2.5)
   return t:finish(4)
end

return { take = take }
