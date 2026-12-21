-- Production entry point. The two timeline modules also open on their own
-- in Recorder once the fixtures have been prepared.
local h = film.host
local G = film.include('grid.lua')
local usage = [[tern film --run lib/film/examples/launch-video/film.lua [take NAME...] [options]
  --cadence                direct Cadence-Inline instead of the full showcase
  --props ZIP|DIR          Cadence's six original field documents
  --prepare                build the captures' inputs and score, without rendering
  --record                 record the live agent sessions again
  --draft                  half-resolution preview
  --stills BEAT,...        render individual frames, or these beats in a sheet
  --sheet [--every BEATS]  contact sheet (default step: one beat)
  --from BEAT --to BEAT    limit the film or sheet
  --crop X,Y,W,H           preview a take's rectangle, in CSS px
  --mute                   skip the score
  --fresh | --recut        re-record takes or use matching frames from earlier builds
  --out FILE               override the output filename
  --bin PATH --omp CMD     choose the Tern and omp executables]]

local function path(s)
   return if s:sub(1, 1) == '/' then s else G.join(h.cwd, s)
end

local function number(s, flag)
   local n = tonumber(s)
   assert(n and math.abs(n) < math.huge, `--{flag} expects a finite number: {s}`)
   return n
end

local function csv(text, flag)
   local result = string.split(text, ',')
   for i, value in ipairs(result) do result[i] = number(value, flag) end
   return result
end

local function parse(args)
   local flags = {cadence=true, draft=true, prepare=true, record=true, sheet=true, mute=true, fresh=true, recut=true}
   local valued = {props=true, stills=true, from=true, to=true, every=true, crop=true, out=true, bin=true, omp=true}
   local opt, names = {}, {}
   local i = 1
   while i <= #args do
      local arg = args[i]
      local key, value = arg:match('^%-%-([%w-]+)=(.*)$')
      key = key or arg:match('^%-%-(.+)$')
      if arg == '-h' or arg == '--help' then h.log(usage); return end
      if flags[key] and value == nil then
         opt[key] = true
      elseif valued[key] then
         if not value then i += 1; value = args[i] end
         assert(value and value ~= '', `--{key} needs a value`)
         opt[key] = value
      elseif arg:sub(1, 1) == '-' then
         error(`unknown option: {arg}\n{usage}`, 0)
      else
         table.insert(names, arg)
      end
      i += 1
   end
   if #names > 0 then
      assert(table.remove(names, 1) == 'take' and #names > 0, usage)
      assert(#names == 1 or not opt.out, '--out needs a single take')
   end
   assert(not opt.props or opt.cadence, '--props needs --cadence')
   assert(not (opt.fresh and opt.recut), 'use --fresh or --recut, not both')
   if opt.crop then
      assert(#names > 0, '--crop needs a take')
      opt.crop = csv(opt.crop, 'crop')
      assert(#opt.crop == 4 and opt.crop[3] > 0 and opt.crop[4] > 0, '--crop expects X,Y,W,H in CSS px')
   end
   if opt.stills then opt.stills = csv(opt.stills, 'stills') end
   for _, key in ipairs({'from', 'to', 'every'}) do
      if opt[key] then opt[key] = number(opt[key], key) end
   end
   assert((opt.every or 1) > 0 and (opt.to or math.huge) >= (opt.from or 0), 'expected --from <= --to and a positive --every')
   return opt, names
end

local function run(argv)
   h.run(argv, {cwd = G.ROOT, inherit = true})
end

-- Only the native editor resolves the cue times: handoffs, repeated
-- material and synthetic lifts must agree with the picture at every speed.
local function score(out, plan)
   for _, cue in ipairs(plan.cues) do
      if cue.dur == 0 then cue.dur = nil end
   end
   local sheet = {bpm = plan.bpm, tail = plan.tail, sections = plan.sections, cues = plan.cues}
   local payload = h.json(sheet)
   local inputs = {payload, h.audio.revision}
   for _, file in ipairs({'score.lua', 'voices.lua', 'mix.lua'}) do
      table.insert(inputs, h.read(G.join(film.root, file)))
   end
   local key = h.hash(table.concat(inputs, '\0'))
   local cues, wav, stamp = out .. '/cues.json', out .. '/score.wav', out .. '/score.hash'
   if not h.exists(cues) or h.read(cues) ~= payload then h.write(cues, payload) end
   if h.exists(wav) and h.exists(stamp) and h.read(stamp) == key then return end
   h.log(`Scoring {#sheet.cues} cues at {sheet.bpm} BPM`)
   -- Keep the multi-track session out of the compositor's address space.
   run({h.bin, 'film', '--run', G.join(film.root, 'score.lua'), cues, wav})
   h.write(stamp, key)
end

local function beats(opt, duration)
   if opt.stills then return opt.stills end
   local start, stop, step = opt.from or 0, opt.to or duration, opt.every or 1
   assert(stop >= start, '--from is past the end of the film')
   local frames = {}
   for i = 0, math.floor((stop - start) / step + 1e-6) do frames[i + 1] = start + i * step end
   return frames
end

local function render(input, opt, base, duration)
   for _, key in ipairs({'draft', 'fresh', 'recut'}) do
      if opt[key] then table.insert(input, '--' .. key) end
   end
   local out = if opt.out then path(opt.out) else base .. (opt.draft and '-draft.mp4' or '.mp4')
   if opt.sheet or opt.stills then
      local frames = beats(opt, duration)
      local stem = out:gsub('%.[^./]+$', '')
      local single = opt.out and out:match('%.png$') and (opt.sheet or #frames == 1)
      if opt.sheet then
         run(G.concat(input, '--mute', '--sheet', table.concat(frames, ','), '--out', single and out or stem .. '-sheet.png'))
      else
         for _, beat in ipairs(frames) do
            run(G.concat(input, '--mute', '--still', tostring(beat), '--out', single and out or `{stem}-b{beat}.png`))
         end
      end
      return
   end
   if opt.mute then table.insert(input, '--mute') end
   for _, key in ipairs({'from', 'to'}) do
      if opt[key] then table.insert(input, '--' .. key); table.insert(input, tostring(opt[key])) end
   end
   run(G.concat(input, '--out', out))
end

local function main(args)
   local opt, names = parse(args)
   if not opt then return end
   local cut = if opt.cadence then film.include('production.lua') else {
      project = 'showcase.lua', out = G.OUT, name = 'tern-showcase',
      ending = {'paper', 'browser', 'notebook', 'remote', 'all', 'phone'},
   }
   local out = cut.out
   local project = G.join(film.root, cut.project)
   local bin = if opt.bin then path(opt.bin) else h.bin
   assert(h.exists(bin), `no Tern executable at {bin}`)
   local tools = {bin = bin, omp = opt.omp or 'omp', record = opt.record,
      out = out, props = opt.props and path(opt.props)}
   local command = {bin, 'film', project, '--dir', G.ROOT}
   local actors = film.include('takes.lua').cast(cut.ending, cut.actors)
   h.mkdir(out)
   if #names > 0 then
      for _, name in ipairs(names) do
         local take = actors.prepare(name, tools)
         local file = `{out}/scenarios/{name}.json`
         h.write(file, h.json({bpm = G.BPM, fps = G.FPS, preview = name, crop = opt.crop, takes = {[name] = take}}))
         if not opt.prepare then render(G.concat(command, '--data', file), opt, G.join(out, name), take.duration) end
      end
      return
   end
   local takes = {}
   for _, name in ipairs(actors.names) do takes[name] = actors.prepare(name, tools) end
   h.write(out .. '/fixtures.json', h.json({bpm = G.BPM, fps = G.FPS, takes = takes}))
   local duration = 0
   local music = not (opt.mute or opt.stills or opt.sheet)
   if music or (opt.sheet and not opt.stills) then
      local file = out .. '/plan.json'
      run(G.concat(command, '--plan', file))
      local plan = h.decode(h.read(file))
      if music then score(out, plan) end
      duration = plan.to
   end
   if not opt.prepare then
      render(command, opt, G.join(out, cut.name), duration)
   end
end

return {main = main}
