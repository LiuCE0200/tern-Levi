-- Cadence’s four field windows. Tern draws the documents and blocks; the web and screen
-- surfaces that have no headless renderer are supplied as inlays.
local h = film.host
local G = film.include('grid.lua')
local S = film.include('story.lua')

-- Only the requested prop crosses from the archive. Never unpack footage or run archive code.
local function prop(tools, name)
   local original = G.join(G.ROOT, 'target', 'flight', 'fieldwork')
   local restored = G.join(tools.out, 'props', name)
   local source = tools.props
   if not source then
      local stock = G.join(original, 'inline', 'props', name)
      if h.exists(stock) then return stock end
      if h.exists(restored) then return restored end
      source = G.join(original, 'Inline-Edit.zip')
   elseif source:sub(1, 1) ~= '/' then
      source = G.join(h.cwd, source)
   end
   if source:lower():sub(-4) == '.zip' and h.exists(source) then
      local bytes, err, status = h.run({ 'unzip', '-p', source, 'props/' .. name }, { check = false })
      assert(status == 0, `cannot extract props/{name} from {source}: {err}`)
      h.write(restored, bytes)
      return restored
   end
   local file = G.join(source, name)
   if h.exists(file) then return file end
   error(`Cadence needs {name}: pass --props /path/to/Inline-Edit.zip or --props /path/to/props`)
end

-- A saved document can change in place. Include its contents in the replay key.
local function revision(file)
   return '# ' .. h.hash(h.read(file))
end

local function paper(tools)
   local pdf = prop(tools, 'Arctic tern 4172.pdf')
   return film.include('takes/paper.lua').readPaper(pdf, 1.25):before(revision(pdf))
end

local function notebook(tools)
   local files, versions = {}, {}
   for i, name in ipairs({ 'crossings.ipynb', 'migration.py', 'tracks.csv' }) do
      files[i] = prop(tools, name)
      versions[i] = revision(files[i])
   end
   -- Show the saved rich output without starting a kernel.
   local notebook = film.include('takes/notebook.lua')
   local quoted = {}
   for i, file in ipairs(files) do quoted[i] = G.shell(file) end
   local stage = 'mkdir notes && cp ' .. table.concat(quoted, ' ') .. ' notes/'
   local t = G.take('notebook', { size = S.DESK })
   t:before(
      S.desk('committed'),
      'run ' .. G.quote(stage) .. ' done',
      'ready',
      notebook.open('notes'),
      'zoom',
      'notebook select 0',
      'move 1004 320',
      'wait 600',
      versions
   )
   t:key(0.5, 'ArrowDown'):cue(0.5, 'tap')
   notebook.glide(t, 0.75)
   return t:cue(1.75, 'tick'):track('output', '.nbo-img'):finish(4)
end

local function browser(tools)
   local file = prop(tools, 'atlas.svg')
   local page = '.tn-pane.on .kit-web-page'
   local url = G.quote('http://localhost:4172/atlas.svg')
   local report = 'webview ' .. G.quote(page)
   local t = G.take('browser', { size = S.DESK })
   t:before(
      S.desk('committed'),
      'browser open ' .. url,
      'zoom',
      report .. ' url ' .. url,
      report .. ' title "Atlantic flyway · Sterna"',
      report .. ' loading 1',
      report .. ' painted',
      'move 512 15',
      'wait 650'
   )
   return t:track('viewport', page):inlay('viewport', file, 0):cue(0.5, 'pop'):finish(4)
end

-- The loopback station’s 1280 × 800 display, with Kristine Sowl’s public-domain USFWS photo.
local function station(tools)
   local file = prop(tools, 'sowl.jpg')
   local t = G.take('station', { size = S.DESK, env = { STENCIL_SCREEN_SOURCE = 'synthetic' } })
   t:before(
      S.desk('committed'),
      'session rename "Sterna"',
      'rename "Tracks"',
      'tabs vertical',
      'remote loopback ada@greenland',
      'remote identity greenland ada tailscale mac ada',
      'remote state greenland connected',
      'session rename "Field station"',
      'rename "Observations"',
      'ready',
      'move 370 17',
      'wait 550',
      'remote popover greenland',
      'wait 500'
   )
   t:key(1.5, 'Escape'):sync(1.5, 'screen open', 'screen wait', 'zoom', 'move 320 22', 'wait 650'):cue(1.5, 'enter')
   return t:track('toolbar', '.sc-bar'):track('viewport', '.sc-canvas')
      :inlay('viewport', file, 1.5, { aspect = 1.6, position = { 0.5, 0.61 } }):finish(4)
end

return {
   project = 'cadence.lua', out = G.OUT .. '/cadence', name = 'Cadence-Inline',
   ending = {'all', 'paper', 'browser', 'notebook', 'station'},
   actors = {paper = paper, notebook = notebook, station = station, browser = browser},
}
