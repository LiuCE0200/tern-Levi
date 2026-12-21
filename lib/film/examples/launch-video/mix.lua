-- The dry stems stay intact for metering and the kick-only remaster.
local A = film.host.audio
local SR, TAU = 48000, 2 * math.pi
local GLIDE = math.round(0.03 * SR)
local DUCK_DB, BUILD_DIP_DB, THIN_TRIM_DB = 6, -7, 0.8
local TARGET_LUFS, CEILING_DBTP, CLIP_DB, MAX_JUMP = -14, -1, -5.2, 0.23
local SECTION_TRIM_DB = { intro = -3.4, groove = { -0.95, 0, 1.15 }, build = 0, outro = 0 }
local SECTION_REVERB = { intro = 1.6, groove = 1, build = 1.3, outro = 3 }
local MUSIC = { "kick", "bass", "sub", "clap", "hats", "perc", "keys", "hook", "pad", "fx" }
local PLATE = { keys = 0.20, hook = 0.28, pad = 0.35, hats = 0.10, clap = 0.12, perc = 0.12, fx = 0.25 }
local ROOM = { clap = 0.45, perc = 0.25 }
local RT60 = { plate = 1.8, room = 0.4, hall = 3.2 }

local function db(value)
   return 10 ^ (value / 20)
end

local function ramp(i, count)
   return 0.5 - 0.5 * math.cos(math.pi * (i + 0.5) / count)
end

local function copy(channel)
   local out = buffer.create(buffer.len(channel))
   buffer.copy(out, 0, channel)
   return out
end

local function add(dest, audio, gain)
   A.mix(dest[1], audio[1], 0, gain)
   A.mix(dest[2], audio[2], 0, gain)
end

local function scale(audio, gain)
   A.mul(audio[1], gain)
   A.mul(audio[2], gain)
end

-- Fill a held value by doubling the run, rather than visiting every sample.
local function hold(curve, first, last, value)
   if first >= last then return end
   if value == 0 then
      buffer.fill(curve, 8 * first, 0, 8 * (last - first))
      return
   end
   buffer.writef64(curve, 8 * first, value)
   local run = 1
   while run < last - first do
      buffer.copy(curve, 8 * (first + run), curve, 8 * first, 8 * math.min(run, last - first - run))
      run *= 2
   end
end

-- Each named space has its own stereo impulse. The top dies faster than the body.
local impulses = {}
local function impulse(name)
   if impulses[name] then return impulses[name] end
   local rt60 = RT60[name]
   local stream = A.rng(name)
   local count = math.round(rt60 * 1.3 * SR)
   local delay, rise, fall = math.round(0.012 * SR), math.round(0.006 * SR), math.round(0.05 * SR)
   local sides = {}
   for side = 1, 2 do
      local raw = stream:noise(count)
      local body = A.filter(raw, "bandpass", 250, 2, 1800)
      local air = A.filter(raw, "bandpass", 1800, 2, 7000)
      local tail = buffer.create(8 * (count + delay))
      local energy = 0
      for i = 0, count - 1 do
         local t = i / SR
         local x = buffer.readf64(body, 8 * i) * math.exp(-6.91 * t / rt60)
            + 0.8 * buffer.readf64(air, 8 * i) * math.exp(-6.91 * t / (rt60 * 0.6))
         if i < rise then x *= ramp(i, rise) end
         if i >= count - fall then x *= ramp(count - 1 - i, fall) end
         energy += x * x
         buffer.writef64(tail, 8 * (delay + i), x)
      end
      A.mul(tail, 1 / math.sqrt(energy))
      sides[side] = tail
   end
   impulses[name] = sides
   return sides
end

local function reverb(send, name)
   if not send or (A.peak(send[1]) == 0 and A.peak(send[2]) == 0) then return nil end
   local tail = impulse(name)
   return { A.convolve(send[1], tail[1]), A.convolve(send[2], tail[2]) }
end

local function ping_pong(sound, delay)
   local out = { copy(sound[1]), copy(sound[2]) }
   local echo = copy(sound[1])
   A.mix(echo, sound[2], 0)
   A.mul(echo, 0.5)
   for tap = 1, 6 do
      if tap * delay >= buffer.len(echo) / 8 then break end
      echo = A.filter(echo, "lowpass", 4500, 1)
      if tap > 1 then A.mul(echo, 0.5) end
      A.mix(out[tap % 2 + 1], echo, tap * delay, 0.4 * math.sqrt(2))
   end
   return out
end

-- A 5 ms dip at each kick. Overlapping releases take the deeper cut.
local function duck(length, kicks, depth)
   local release = 0.12
   local count = math.round(release * 5 * SR)
   local shape = buffer.create(8 * count)
   for i = 0, count - 1 do
      local t = i / SR
      buffer.writef64(shape, 8 * i, db(-depth * math.min(t / 0.005, 1) * math.exp(-t / release)))
   end
   local gain = buffer.create(length * 8)
   hold(gain, 0, length, 1)
   for _, at in ipairs(kicks) do
      for i = math.max(0, -at), math.min(count, length - at) - 1 do
         local pos = (at + i) * 8
         buffer.writef64(gain, pos, math.min(buffer.readf64(gain, pos), buffer.readf64(shape, i * 8)))
      end
   end
   return gain
end

-- Warm up the filter bank before opening it, then blend both edges over 5 ms.
local function sweep_region(audio, first, last, low, high, duration)
   local lead = math.min(first, math.round(0.05 * SR))
   local count = last - first
   local curve = buffer.create(8 * (count + lead))
   hold(curve, 0, lead, low)
   for i = 0, count - 1 do
      local t = math.min(1, i / duration)
      buffer.writef64(curve, 8 * (lead + i), low * (high / low) ^ t)
   end
   local fade = math.round(0.005 * SR)
   local edge = math.min(fade, math.floor(count / 2))
   local region = buffer.create(buffer.len(curve))
   for _, channel in ipairs(audio) do
      buffer.copy(region, 0, channel, 8 * (first - lead), buffer.len(region))
      local wet = A.sweep(region, curve)
      for i = 0, edge - 1 do
         local blend = ramp(i, fade)
         local a, b = 8 * (lead + i), 8 * (lead + count - 1 - i)
         local x, y = buffer.readf64(region, a), buffer.readf64(region, b)
         buffer.writef64(wet, a, x + (buffer.readf64(wet, a) - x) * blend)
         buffer.writef64(wet, b, y + (buffer.readf64(wet, b) - y) * blend)
      end
      buffer.copy(channel, 8 * first, wet, 8 * lead, 8 * count)
   end
end

local function prepare(session)
   local plan, kicks = session.plan, session.kicks
   local sample = plan.grid.sample
   local stems = table.clone(session.stems)
   if stems.bass and #kicks > 0 then
      stems.bass = { copy(stems.bass[1]), copy(stems.bass[2]) }
      scale(stems.bass, duck(plan.length, kicks, DUCK_DB))
   end
   if stems.keys then
      local shelf = { A.shelf(false, 900, 3.5) }
      local keys = {}
      for side, input in ipairs(stems.keys) do
         keys[side] = A.sos(A.filter(A.soft_clip(input, 0.5, 0), "highpass", 180), shelf)
      end
      for i = 0, plan.length - 1 do
         local tremolo = 0.12 * math.sin(TAU * 4.3 * (i / SR))
         buffer.writef64(keys[1], 8 * i, buffer.readf64(keys[1], 8 * i) * (1 + tremolo))
         buffer.writef64(keys[2], 8 * i, buffer.readf64(keys[2], 8 * i) * (1 - tremolo))
      end
      stems.keys = keys
   end
   if stems.pad then stems.pad = { copy(stems.pad[1]), copy(stems.pad[2]) } end
   if #kicks > 0 and (stems.keys or stems.pad) then
      local pump = duck(plan.length, kicks, 0.4 * DUCK_DB)
      if stems.keys then scale(stems.keys, pump) end
      if stems.pad then scale(stems.pad, pump) end
   end
   if stems.hook then stems.hook = ping_pong(stems.hook, sample(0.75)) end
   for _, section in ipairs(plan.sections) do
      local first, last = sample(section.start), sample(section.finish)
      if section.kind == "build" then
         if stems.keys then sweep_region(stems.keys, first, last, 350, 12000, last - first - 1) end
         if stems.pad then sweep_region(stems.pad, first, last, 350, 12000, last - first - 1) end
      elseif section.kind == "intro" and stems.pad then
         sweep_region(stems.pad, first, last, 400, 6000, last - first - 1)
      end
   end
   return stems
end

local function section_curve(plan, value)
   local curve = buffer.create(8 * plan.length)
   local previous
   for i, section in ipairs(plan.sections) do
      local first = plan.grid.sample(section.start)
      local last = if i == #plan.sections then plan.length else plan.grid.sample(section.finish)
      local level = value(section)
      hold(curve, first, last, level)
      if previous then
         local glide = math.min(GLIDE, first)
         for j = 0, glide - 1 do
            buffer.writef64(curve, 8 * (first - glide + j), previous + (level - previous) * j / (glide - 1))
         end
      end
      previous = level
   end
   return curve
end

local function arc_curve(plan)
   local curve = section_curve(plan, function(section)
      local trim = SECTION_TRIM_DB[section.kind]
      if section.kind == "groove" then trim = trim[section.level] end
      return db(trim + (if section.thin then THIN_TRIM_DB else 0))
   end)
   for _, section in ipairs(plan.sections) do
      if section.kind == "build" then
         local first, last = plan.grid.sample(section.start), plan.grid.sample(section.finish)
         local lead = math.max(0, first - GLIDE)
         for i = lead, last - 1 do
            local dip = if i < first then (i - lead) / (first - lead) else (last - i) / (last - first)
            buffer.writef64(curve, 8 * i, buffer.readf64(curve, 8 * i) * db(BUILD_DIP_DB * dip))
         end
      end
   end
   return curve
end

local function gate(audio, first, last, close, reopen, floor)
   local shut, rise = math.round(close * SR), math.round(reopen * SR)
   for _, channel in ipairs(audio) do
      for i = 0, shut - 1 do
         local gain = floor + (1 - floor) * ramp(shut - 1 - i, shut)
         local pos = 8 * (first + i)
         buffer.writef64(channel, pos, buffer.readf64(channel, pos) * gain)
      end
      if floor == 0 then
         hold(channel, first + shut, last - rise, 0)
      else
         for i = first + shut, last - rise - 1 do
            buffer.writef64(channel, 8 * i, buffer.readf64(channel, 8 * i) * floor)
         end
      end
      for i = 0, rise - 1 do
         local gain = floor + (1 - floor) * ramp(i, rise)
         local pos = 8 * (last - rise + i)
         buffer.writef64(channel, pos, buffer.readf64(channel, pos) * gain)
      end
   end
end

local function stops(plan, audio, floor)
   for _, section in ipairs(plan.sections) do
      if section.exit == "stop" then
         gate(audio, plan.grid.sample(section.finish - 1), plan.grid.sample(section.finish), 0.006, 0.003, floor)
      end
   end
end

local function close_outros(plan, audio)
   for i, section in ipairs(plan.sections) do
      if section.kind == "outro" then
         local first, last = plan.grid.sample(section.start + 1), plan.grid.sample(section.finish)
         local stop = if i == #plan.sections then plan.length else last
         sweep_region(audio, first, stop, 14000, 250, last - first)
         for j = first, stop - 1 do
            local gain = math.cos(math.pi / 2 * math.min((j - first) / (last - first), 1)) ^ 2
            buffer.writef64(audio[1], 8 * j, buffer.readf64(audio[1], 8 * j) * gain)
            buffer.writef64(audio[2], 8 * j, buffer.readf64(audio[2], 8 * j) * gain)
         end
      end
   end
end

-- The stop gate is common to all music stems. Apply it to each sum before
-- feeding the reverbs, then leave 40% of the returns ringing through a stop.
local function bus(plan, stems, sends)
   local out
   for _, name in ipairs(MUSIC) do
      local gain = if sends then sends[name] else 1
      if gain and stems[name] then
         if not out then out = { buffer.create(plan.length * 8), buffer.create(plan.length * 8) } end
         add(out, stems[name], gain)
      end
   end
   if out then stops(plan, out, 0) end
   return out
end

local function music_bus(session)
   local plan, stems = session.plan, prepare(session)
   local music = bus(plan, stems)
   local plate = bus(plan, stems, PLATE)
   if plate then
      scale(plate, section_curve(plan, function(section) return SECTION_REVERB[section.kind] end))
   end
   local tails = reverb(plate, "plate")
   local room = reverb(bus(plan, stems, ROOM), "room")
   if not tails then tails = room elseif room then add(tails, room, 1) end
   if tails then
      stops(plan, tails, 0.4)
      add(music, tails, 1)
   end
   A.compress(music[1], music[2], -18, 2.5, 0.01, 0.12, 32)
   scale(music, arc_curve(plan))
   for _, section in ipairs(plan.sections) do
      if section.kind == "build" then
         gate(music, plan.grid.sample(section.finish - 0.25), plan.grid.sample(section.finish), 0.004, 0.002, 0)
      end
   end
   close_outros(plan, music)
   return music
end

local function mixdown(session)
   local audio, stems = music_bus(session), session.stems
   if stems.sfx then add(audio, stems.sfx, 1) end
   local plate = reverb(stems.sfx_plate, "plate")
   if plate then add(audio, plate, 1) end
   local hall = reverb(stems.sfx_hall, "hall")
   if hall then add(audio, hall, 1) end
   return audio
end

local function master_eq(input)
   return A.sos(A.filter(input, "highpass", 25), { A.shelf(false, 800, 1) })
end

local function equalize(audio)
   local side, mid = master_eq(audio[1]), master_eq(audio[2])
   A.mix(side, mid, 0, -1)
   A.mul(side, 0.5)
   A.mix(mid, side, 0)
   side = A.filter(side, "highpass", 160, 6)
   local left = copy(mid)
   A.mix(left, side, 0)
   A.mix(mid, side, 0, -1)
   return { left, mid }
end

-- Odd-length, symmetric Hamming-windowed sinc. Crop the convolution by
-- half the kernel to keep the 3 kHz crossover exactly in phase.
local function crossover(half, hz)
   local kernel = buffer.create((2 * half + 1) * 8)
   local sum = 0
   for i = -half, half do
      local tap = if i == 0 then 2 * hz / SR else math.sin(TAU * hz * i / SR) / (math.pi * i)
      tap *= 0.54 + 0.46 * math.cos(math.pi * i / half)
      buffer.writef64(kernel, 8 * (i + half), tap)
      sum += tap
   end
   A.mul(kernel, 1 / sum)
   return kernel
end

local function master(audio)
   local eq = equalize(audio)
   local level = A.loudness(eq[1], eq[2])
   if level == -math.huge then return eq end
   local drive = db(TARGET_LUFS - level)
   -- The crossover is linear: reuse its low band as the drive changes.
   local kernel = crossover(127, 3000)
   local low = { A.convolve(eq[1], kernel, 127), A.convolve(eq[2], kernel, 127) }
   local out
   for _ = 1, 6 do
      out = { A.deess(eq[1], eq[2], low[1], low[2], drive, MAX_JUMP, 0.001, 0.001, 0.01) }
      for channel = 1, 2 do
         out[channel] = A.filter(A.soft_clip(out[channel], db(CLIP_DB), 0.6), "highpass", 15, 1)
      end
      A.limit(out[1], out[2], db(CEILING_DBTP - 0.15), 0.003, 0.01, 0.06)
      local err = TARGET_LUFS - A.loudness(out[1], out[2])
      if math.abs(err) < 0.02 then break end
      drive *= db(err)
   end
   local fade = math.round(0.02 * SR)
   for _, channel in ipairs(out) do
      for i = 0, fade - 1 do
         local pos = buffer.len(channel) - 8 * (i + 1)
         buffer.writef64(channel, pos, buffer.readf64(channel, pos) * ramp(i, fade))
      end
   end
   return out
end

local function render(session)
   return master(mixdown(session))
end

return { render = render, master_eq = master_eq }
