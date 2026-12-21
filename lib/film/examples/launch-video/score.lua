-- tern film --run lib/film/examples/launch-video/score.lua CUES.json OUT.wav [--no-sfx] [--report]
-- Time is in beats until a hit is placed. Sample and step positions start at zero.
local h = film.host
local A = h.audio
local V = film.include('voices.lua')
local M = film.include('mix.lua')
local SR = 48000
local SWING = 0.54
local STRUM = 0.004 * SR

-- G major, one chord per bar. The pad doubles the two highest notes an octave up.
local function voiced(name, root, bass, voicing)
   local keys = string.split(voicing, ' ')
   for i, key in keys do
      keys[i] = V.note(key)
   end
   local pad = table.clone(keys)
   table.insert(pad, keys[#keys - 1] + 12)
   table.insert(pad, keys[#keys] + 12)
   return {name = name, root = V.note(root .. '4'), bass = V.note(bass), keys = keys, pad = pad}
end

local CHORDS = {
   voiced('Cmaj9', 'C', 'C2', 'E3 G3 B3 D4'),
   voiced('D6/9', 'D', 'D2', 'F#3 A3 B3 E4'),
   voiced('Em9', 'E', 'E2', 'G3 B3 D4 F#4'),
   voiced('Gmaj9/B', 'G', 'B1', 'G3 A3 D4 F#4'),
}
local FINAL = voiced('Gmaj9', 'G', 'G1', 'D3 G3 A3 B3 D4 F#4')

-- A digit is velocity (9 loudest), a dot a rest. Alternate keys and bass by bar.
local KICK = '9...9...9...9...'
local CLAP = '....9.......9...'
local HAT = '83.483.483.483.5'
local OPEN_HAT = '..8...8...8...8.'
local SHAKER = '8253825382538254'
local RIDE = '7.5.7.5.7.5.7.5.'
local BONGO_HIGH = '...6.........5..'
local BONGO_LOW = '.......5...6....'
local KEYS = {'7..6..7....6..7.', '7.....7..5.6..7.'}
local BUILD_KEYS = '6.7.6.7.6.7.6.7.'
local FILL = '6.567789'

-- Pitched lines are step:note, or step:degree relative to the chord's bass.
local function marks(line, degrees)
   local result = {}
   for step, value in string.gmatch(line, '(%d+):(%S+)') do
      table.insert(result, {step = tonumber(step), pitch = if degrees then degrees[value] else V.note(value)})
   end
   return result
end

local DEGREES = {['1'] = 0, ['5'] = 7, ['8'] = 12}
local BASS = {
   marks('0:1 3:1 6:8 8:1 11:1 14:8', DEGREES),
   marks('0:1 3:1 6:8 8:1 10:5 11:8 14:8', DEGREES),
}
local HOOK = {
   marks('0:E5 3:D5 6:B4 8:D5 12:A4 14:B4'),
   marks('2:G4 4:A4 6:B4 9:D5 12:E5'),
   marks('0:E5 3:D5 6:B4 8:D5 12:E5 14:G5'),
   marks('2:G5 4:E5 6:D5 9:B4 12:D5'),
}
local FILL_TOMS = marks('5:D3 6:B2 7:G2')

local PART_LEVEL = {
   kick = 1, clap = 1, hat = 1, open = 1, bass = 1, keys = 1, pad = 1,
   hook = 2, shaker = 2, bongo = 2, hook2 = 3, ride = 3,
}
local KIND_PARTS = {
   intro = {shaker = true, pad = true},
   build = {hat = true, pulse = true, pad = true},
   outro = {},
}
local DRUMS = {kick = true, clap = true, hat = true, open = true, shaker = true, ride = true, bongo = true}
local STEMS = {'kick', 'bass', 'sub', 'clap', 'hats', 'perc', 'keys', 'hook', 'pad', 'fx', 'sfx', 'sfx_plate', 'sfx_hall'}

-- Peak of one voice before mastering.
local MIX = {
   kick = 0.62, clap = 0.50, hat = 0.175, open = 0.15, shaker = 0.125, ride = 0.09,
   bongo = 0.10, snare = 0.30, tom = 0.34, bass = 0.21, keys = 0.085, hook = 0.36,
   hook2 = 0.14, pad = 0.10, crash = 0.14, swell = 0.035, riser = 0.05, sub = 0.30,
}
-- UI levels relative to the mastered kick (dB), plate send, hall send.
local SFX_TRIM_DB = -5
local INTRO_SFX_DB = 8
local SFX_MIX = {
   tap = {-18, 0.06, 0}, enter = {-15, 0.08, 0}, send = {-15, 0.15, 0},
   pop = {-16, 0.18, 0}, tick = {-21, 0.08, 0}, lift = {-19, 0.15, 0},
   land = {-11, 0.10, 0}, fail = {-13, 0.12, 0}, pass = {-15, 0.30, 0},
   whip = {-13, 0.10, 0}, hit = {-5, 0, 0.5}, notify = {-14, 0.22, 0},
}

-- Round ties to even, including fractional cue positions and velocity accents.
local function round(value)
   local lower = math.floor(value)
   local fraction = value - lower
   return if fraction > 0.5 or (fraction == 0.5 and lower % 2 == 1) then lower + 1 else lower
end

local function gridAt(bpm)
   local function sample(beat)
      return round(beat * 60 * SR / bpm)
   end
   local function step(start, index)
      local late = if index % 2 == 1 then (SWING - 0.5) * 0.5 else 0
      return sample(start + index / 4 + late)
   end
   return {bpm = bpm, sample = sample, step = step}
end

local SHEET_KEYS = {bpm = true, tail = true, sections = true, cues = true}
local SECTION_KEYS = {name = true, bars = true, kind = true, level = true, enter = true, exit = true, thin = true}
local CUE_KEYS = {beat = true, kind = true, gain = true, pan = true, dur = true}
local EXITS = {fill = true, ['break'] = true, stop = true}

local function checkKeys(raw, allowed, label)
   if type(raw) ~= 'table' then error(label .. 'expected an object', 0) end
   local unknown
   for key in raw do
      if not allowed[key] and (not unknown or tostring(key) < unknown) then unknown = tostring(key) end
   end
   if unknown then error(label .. `unknown key '{unknown}'`, 0) end
end

local function array(value, key)
   if value == nil then return {} end
   if type(value) ~= 'table' then error(key .. ' must be an array', 0) end
   local index = 0
   for i in value do
      index += 1
      if i ~= index then error(key .. ' must be an array', 0) end
   end
   return value
end

local function number(value, default, label)
   if value == nil and default ~= nil then return default end
   if type(value) ~= 'number' or not (math.abs(value) < math.huge) then
      error(label .. ' must be a number', 0)
   end
   return value
end

local function readSection(raw, index, start, phase)
   if type(raw) ~= 'table' then error(`section {index}: expected an object`, 0) end
   local name = if raw.name == nil then tostring(index) else tostring(raw.name)
   local label = `section '{name}': `
   checkKeys(raw, SECTION_KEYS, label)
   local kind = raw.kind
   local level = if raw.level == nil then 1 else raw.level
   local enter = if raw.enter == h.null then nil else raw.enter
   local exit = if raw.exit == h.null then nil else raw.exit
   if kind ~= 'groove' and not KIND_PARTS[kind] then error(label .. `unknown kind '{kind}'`, 0) end
   if level ~= 1 and level ~= 2 and level ~= 3 then error(label .. `level {level} is not 1, 2 or 3`, 0) end
   if enter ~= nil and enter ~= 'drop' then error(label .. `unknown enter '{enter}'`, 0) end
   if exit ~= nil and not EXITS[exit] then error(label .. `unknown exit '{exit}'`, 0) end
   if type(raw.bars) ~= 'number' or raw.bars < 1 or raw.bars % 1 ~= 0 then
      error(label .. 'bars must be a positive whole number', 0)
   end
   if raw.thin ~= nil and type(raw.thin) ~= 'boolean' then error(label .. 'thin must be a boolean', 0) end
   local thin = raw.thin or false
   local restart = enter == 'drop' or kind == 'build' or kind == 'outro'
   return {
      name = name, kind = kind, bars = raw.bars, level = level, enter = enter, exit = exit, thin = thin,
      start = start, finish = start + raw.bars * 4, phase = if restart then 0 else phase,
      label = if kind == 'groove' then `groove {level}` .. (if thin then ' thin' else '') else kind,
   }
end

local function readCue(raw, index)
   local label = `cue {index}: `
   checkKeys(raw, CUE_KEYS, label)
   if raw.kind ~= 'stab' and not SFX_MIX[raw.kind] then error(label .. `unknown kind '{raw.kind}'`, 0) end
   local beat = number(raw.beat, nil, label .. 'beat')
   local gain = number(raw.gain, 0, label .. 'gain')
   local pan = number(raw.pan, 0, label .. 'pan')
   local dur = number(raw.dur, 0.5, label .. 'dur')
   if math.abs(pan) > 1 then error(label .. 'pan must be between -1 and 1', 0) end
   if dur < 0 then error(label .. 'dur must not be negative', 0) end
   return {kind = raw.kind, beat = beat, gain = gain, pan = pan, dur = dur}
end

local function readPlan(sheet)
   checkKeys(sheet, SHEET_KEYS, '')
   local bpm = number(sheet.bpm, 120, 'bpm')
   local tail = number(sheet.tail, 0, 'tail')
   if bpm <= 0 then error('bpm must be positive', 0) end
   if tail < 0 then error('tail must not be negative', 0) end
   local grid = gridAt(bpm)
   local sections, bars, cues = {}, {}, {}
   local phase = 0
   for i, raw in array(sheet.sections, 'sections') do
      local section = readSection(raw, i - 1, #bars * 4, phase)
      sections[i] = section
      for bar = 0, section.bars - 1 do
         local loop = section.phase + bar
         local chord = if section.kind == 'outro' then FINAL else CHORDS[loop % #CHORDS + 1]
         table.insert(bars, {section = section, start = section.start + bar * 4, chord = chord, phase = loop})
      end
      phase = section.phase + section.bars
   end
   if #sections == 0 then error('no sections', 0) end
   for i, raw in array(sheet.cues, 'cues') do
      cues[i] = readCue(raw, i - 1)
   end
   local length = grid.sample(#bars * 4) + round(tail * SR)
   return {grid = grid, sections = sections, bars = bars, cues = cues, tail = tail, length = length}
end

local function plays(section, part)
   if section.kind ~= 'groove' then return KIND_PARTS[section.kind][part] end
   return (PART_LEVEL[part] or 9) <= section.level and not (section.thin and (part == 'kick' or part == 'bass'))
end

local function rests(section, part, beat)
   local left = section.finish - beat
   if section.kind == 'build' then return left <= 0.25 end
   if section.exit == 'stop' then return left <= 1 end
   if section.exit == 'break' then return left <= 2 and (DRUMS[part] or part == 'bass') end
   return section.exit == 'fill' and left <= 1 and DRUMS[part] and part ~= 'kick'
end

local function db(level)
   return 10 ^ (level / 20)
end

local function humanize(stream, velocity)
   return velocity * db(0.6 * stream:normal())
end

-- Equal-power pan with unity at centre. A.mix clips both ends to the stem.
local ROOT_TWO = math.sqrt(2)
local function mix(stem, at, sound, gain, pan)
   local angle = ((pan or 0) + 1) * math.pi / 4
   local left, right = sound, sound
   if type(sound) == 'table' then left, right = sound[1], sound[2] end
   A.mix(stem[1], left, at, gain * ROOT_TWO * math.cos(angle))
   A.mix(stem[2], right, at, gain * ROOT_TWO * math.sin(angle))
end

-- Test the unswung beat for rests and crescendos; swing only the sample position.
local function steps(plan, part, patterns, play)
   for _, bar in plan.bars do
      local section = bar.section
      if not plays(section, part) then continue end
      local pattern = if type(patterns) == 'string' then patterns else patterns[bar.phase % #patterns + 1]
      for step = 0, #pattern - 1 do
         local mark = string.byte(pattern, step + 1)
         if mark == 46 then continue end -- '.'
         local beat = bar.start + step / 4
         if rests(section, part, beat) then continue end
         local velocity = (mark - 48) / 9
         if section.kind == 'build' then
            velocity *= 0.25 + 0.75 * (beat - section.start) / (section.bars * 4)
         end
         play(bar, step, plan.grid.step(bar.start, step), velocity)
      end
   end
end

local function arrangeDrums(session)
   local plan, stems, feel = session.plan, session.stems, A.rng('drums')
   steps(plan, 'kick', KICK, function(_, _, at, velocity)
      mix(stems.kick, at, V.kick_voice(), MIX.kick * velocity)
      table.insert(session.kicks, at)
      table.insert(session.groove_kicks, at)
   end)
   steps(plan, 'clap', CLAP, function(_, _, at, velocity)
      mix(stems.clap, at, V.clap_voice(), MIX.clap * velocity)
   end)
   local function percussion(stem, part, pattern, voice, pan)
      steps(plan, part, pattern, function(_, step, at, velocity)
         mix(stem, at, voice(step), MIX[part] * humanize(feel, velocity), pan)
      end)
   end
   percussion(stems.hats, 'hat', HAT, function(step) return V.hat_voice(0.03, 0.12, step % 4) end, -0.1)
   percussion(stems.hats, 'open', OPEN_HAT, function() return V.hat_voice(0.07, 0.18, 4, 0.025) end, 0.15)
   percussion(stems.hats, 'shaker', SHAKER, function(step) return V.shaker_voice(step % 3) end, 0.4)
   percussion(stems.hats, 'ride', RIDE, function() return V.ride_voice() end, -0.35)
   percussion(stems.perc, 'bongo', BONGO_HIGH, function() return V.drum_voice(V.note('G4'), 0.045) end, -0.3)
   percussion(stems.perc, 'bongo', BONGO_LOW, function() return V.drum_voice(V.note('E4'), 0.045) end, -0.2)
end

local function arrangeBass(session)
   local plan, feel = session.plan, A.rng('bass')
   local grid = plan.grid
   for _, bar in plan.bars do
      if not plays(bar.section, 'bass') then continue end
      local line = BASS[bar.phase % #BASS + 1]
      for i, mark in line do
         local step = mark.step
         if rests(bar.section, 'bass', bar.start + step / 4) then continue end
         local following = if i < #line then line[i + 1].step else 16
         local held = grid.sample(math.min(following - step, 2) / 4 * 0.9)
         local voice = V.bass_note(bar.chord.bass + mark.pitch, held)
         local velocity = humanize(feel, if step % 4 == 0 then 1 else 0.85)
         mix(session.stems.bass, grid.step(bar.start, step), voice, MIX.bass * velocity)
      end
   end
end

-- Strum low-left to high-right. Level 3 doubles the top note an octave up.
local function strum(stem, at, chord, gate, accent, gain, cutoff, wide, spread)
   local keys = chord.keys
   local count = #keys + (if wide then 1 else 0)
   local width = spread or (if wide then 0.55 else 0.3)
   for i = 1, count do
      local midi = keys[i] or (keys[#keys] + 12)
      local pan = width * (2 * (i - 1) / (count - 1) - 1)
      local level = MIX.keys * gain * (if i > #keys then 0.5 else 1)
      mix(stem, at + round((i - 1) * STRUM), V.keys_note(midi, gate, accent, cutoff), level, pan)
   end
end

local function arrangeKeys(session)
   local plan, feel = session.plan, A.rng('keys')
   local gate = plan.grid.sample(0.3)
   local function play(bar, _, at, velocity)
      local accent = math.max(1, round(velocity * 9))
      strum(session.stems.keys, at, bar.chord, gate, accent, humanize(feel, 1), 16000, bar.section.level == 3)
   end
   steps(plan, 'keys', KEYS, play)
   steps(plan, 'pulse', BUILD_KEYS, play)
end

local function arrangeHook(session)
   local plan, feel = session.plan, A.rng('hook')
   local stem = session.stems.hook
   for _, bar in plan.bars do
      if not plays(bar.section, 'hook') then continue end
      for _, mark in HOOK[bar.phase % #HOOK + 1] do
         local step = mark.step
         if rests(bar.section, 'hook', bar.start + step / 4) then continue end
         local at = plan.grid.step(bar.start, step)
         local accent = if step % 4 == 0 then 0.95 elseif step % 2 == 0 then 0.85 else 0.72
         local velocity = humanize(feel, accent)
         mix(stem, at, V.mallet_note(mark.pitch), MIX.hook * velocity, -0.15)
         if plays(bar.section, 'hook2') then
            mix(stem, at, V.pluck_note(mark.pitch + 12), MIX.hook2 * velocity, 0.35)
         end
      end
   end
end

local function arrangePad(session)
   local grid = session.plan.grid
   for _, bar in session.plan.bars do
      if not plays(bar.section, 'pad') then continue end
      local at = grid.sample(bar.start)
      local count = grid.sample(bar.start + 4) - at + round(0.6 * SR)
      mix(session.stems.pad, at, V.pad_chord(bar.chord.pad, count, bar.chord.name), MIX.pad)
   end
end

-- Eighths, sixteenths, then thirty-seconds until the last silent sixteenth.
local function roll(stems, grid, section)
   local beats = section.bars * 4
   local offset = 0
   while offset < beats - 0.25 do
      local at = grid.sample(section.start + offset)
      local onBeat = offset % 1 == 0
      local velocity = (0.2 + 0.8 * offset / beats) * (if onBeat then 1 else 0.8)
      mix(stems.perc, at, V.snare_voice(), MIX.snare * velocity)
      if onBeat then mix(stems.clap, at, V.clap_voice(), MIX.clap * velocity * 0.7) end
      offset += if offset < beats / 2 then 0.5 elseif offset < beats * 0.75 then 0.25 else 0.125
   end
end

local function arrangeTransitions(session)
   local plan, stems = session.plan, session.stems
   local grid = plan.grid
   for _, section in plan.sections do
      local begin, finish = grid.sample(section.start), grid.sample(section.finish)
      if section.enter == 'drop' then
         mix(stems.fx, begin, V.crash_voice(), MIX.crash)
         mix(stems.sub, begin, V.sub_voice(1.2, 0.35), MIX.sub)
      end
      local intro = section.kind == 'intro'
      if section.exit == 'break' or intro then
         local at = grid.sample(section.finish - (if intro then 4 else 2))
         mix(stems.fx, at, V.swell_voice(finish - at, section.name), MIX.swell * (if intro then 0.5 else 1))
      end
      if section.exit == 'fill' then
         for step = 0, #FILL - 1 do
            local mark = string.byte(FILL, step + 1)
            if mark == 46 then continue end
            local at = grid.step(section.finish - 2, step)
            mix(stems.perc, at, V.snare_voice(), MIX.snare * (mark - 48) / 9)
         end
         for _, mark in FILL_TOMS do
            local at = grid.step(section.finish - 2, mark.step)
            mix(stems.perc, at, V.drum_voice(mark.pitch, 0.11), MIX.tom, 0.2)
         end
      end
      if section.kind == 'build' then
         roll(stems, grid, section)
         local count = grid.sample(section.finish - 0.25) - begin
         mix(stems.fx, begin, V.riser_voice(count, section.name), MIX.riser)
      end
   end
end

local function arrangeOutro(session)
   local grid, stems = session.plan.grid, session.stems
   for _, section in session.plan.sections do
      if section.kind ~= 'outro' then continue end
      local begin = grid.sample(section.start)
      local count = grid.sample(section.finish) - begin
      mix(stems.kick, begin, V.kick_voice(), MIX.kick)
      table.insert(session.kicks, begin)
      mix(stems.fx, begin, V.crash_voice(), MIX.crash)
      mix(stems.sub, begin, V.sub_voice(2.5, 0.8), MIX.sub)
      strum(stems.keys, begin, FINAL, count, 9, 1.3, 16000, false, 0.5)
      mix(stems.pad, begin, V.pad_chord(FINAL.pad, count, FINAL.name), MIX.pad * 1.5)
   end
end

local function placeCues(session, sfx)
   local plan, stems = session.plan, session.stems
   for i, cue in plan.cues do
      if not sfx and cue.kind ~= 'stab' then continue end
      local at = plan.grid.sample(cue.beat)
      local bar = plan.bars[math.clamp(math.floor(cue.beat / 4) + 1, 1, #plan.bars)]
      local section = bar.section
      if cue.kind == 'stab' then
         local cutoff = 16000
         if section.kind == 'intro' then
            local progress = (cue.beat - section.start) / (section.bars * 4)
            cutoff = round(1400 * (6000 / 1400) ^ progress)
         end
         strum(stems.keys, at, bar.chord, round(0.2 * SR), 9, db(cue.gain) * 1.25, cutoff, section.level == 3)
         table.insert(session.placed, {i, at})
      else
         -- Streams retain the original zero-based sheet index. The whip's peak,
         -- not the beginning of its attack, must land at the edit point.
         local sound, anchor = V.sound(cue, bar.chord, plan.grid, A.rng(cue.kind .. (i - 1)))
         local start = at - anchor
         local level, plate, hall = table.unpack(SFX_MIX[cue.kind])
         local lift = if section.kind == 'intro' then INTRO_SFX_DB else 0
         local gain = MIX.kick * db(level + cue.gain + SFX_TRIM_DB + lift)
         mix(stems.sfx, start, sound, gain, cue.pan)
         if plate > 0 then mix(stems.sfx_plate, start, sound, gain * plate, cue.pan) end
         if hall > 0 then mix(stems.sfx_hall, start, sound, gain * hall, cue.pan) end
         table.insert(session.placed, {i, start + anchor})
      end
   end
end

local function renderPlan(plan, path, options)
   local stems = {}
   for _, name in STEMS do
      stems[name] = {buffer.create(plan.length * 8), buffer.create(plan.length * 8)}
   end
   local session = {plan = plan, stems = stems, kicks = {}, groove_kicks = {}, placed = {}}
   arrangeDrums(session)
   arrangeBass(session)
   arrangeKeys(session)
   arrangeHook(session)
   arrangePad(session)
   arrangeTransitions(session)
   arrangeOutro(session)
   placeCues(session, options == nil or options.sfx ~= false)
   local master = M.render(session)
   A.wav(path, master[1], master[2])
   if options and options.report then
      local R = film.include('report.lua')
      R.report(session, master, path)
   end
end

local function render(sheet, path, options)
   renderPlan(readPlan(sheet), path, options)
end

local USAGE = 'usage: score.lua CUES.json OUT.wav [--no-sfx] [--report]'
local function main(args)
   local paths, options = {}, {}
   local flags = true
   for _, arg in args do
      if not flags or string.sub(arg, 1, 1) ~= '-' or arg == '-' then
         table.insert(paths, arg)
      elseif arg == '--' then
         flags = false
      elseif arg == '--no-sfx' then
         options.sfx = false
      elseif arg == '--report' then
         options.report = true
      elseif arg == '-h' or arg == '--help' then
         h.log(USAGE)
         h.log('Synthesize a cue sheet as a 48 kHz stereo 24-bit WAV.')
         h.log('  --no-sfx  Leave out UI sounds; keep musical stabs.')
         h.log('  --report  Print measurements and save OUT.png.')
         return
      else
         error(`{USAGE}\nscore.lua: unknown argument {arg}`, 0)
      end
   end
   if #paths ~= 2 then error(USAGE, 0) end
   local ok, plan = pcall(function() return readPlan(h.decode(h.read(paths[1]))) end)
   if not ok then error(`score.lua: {paths[1]}: {plan}`, 0) end
   renderPlan(plan, paths[2], options)
end

return {render = render, main = main}
