-- The score's instruments and UI foley. Time is in seconds inside voices;
-- gates, buffer lengths and the cue points returned by sound are in samples.
local A = film.host.audio
local V = {}
local SR, TAU, MIN_FADE = 48000, 2 * math.pi, 0.002
local sin, cos, exp = math.sin, math.cos, math.exp
local read, write = buffer.readf64, buffer.writef64

function V.note(name)
   local sharp = if name:sub(2, 2) == "#" then 1 else 0
   local key = string.find("C D EF G A B", name:sub(1, 1), 1, true)
   return 12 * (tonumber(name:sub(2 + sharp)) + 1) + key - 1 + sharp
end

function V.hz(midi)
   return 440 * 2 ^ ((midi - 69) / 12)
end

local tonic = V.hz(V.note("G1"))

local function round(x)
   local n = math.floor(x)
   if x - n == 0.5 then return n + n % 2 end
   return math.round(x)
end

local function samples(seconds)
   return round(seconds * SR)
end

local function mono(count)
   return buffer.create(8 * count)
end

local function length(sound)
   return buffer.len(sound) / 8
end

-- Use exact numeric keys, and the pitches rather than the identity of a voicing.
-- Cached sounds are shared: shape them before returning, never at the mix site.
local function cached(render)
   local cache = {}
   return function(...)
      local node = cache
      for i = 1, select("#", ...) do
         local key = select(i, ...)
         if type(key) == "table" then key = table.concat(key, ",") end
         if not node[key] then node[key] = {} end
         node = node[key]
      end
      if not node.sound then node.sound = render(...) end
      return node.sound
   end
end

local function band(sound, low, high)
   return A.filter(sound, "bandpass", low, 2, high)
end

local function unit(sound)
   if type(sound) == "table" then
      local gain = 1 / math.max(A.peak(sound[1]), A.peak(sound[2]))
      A.mul(sound[1], gain)
      A.mul(sound[2], gain)
   else
      A.mul(sound, 1 / A.peak(sound))
   end
   return sound
end

local function edge(left, right, seconds, reverse)
   local n = length(left)
   local count = math.max(samples(seconds or MIN_FADE), samples(MIN_FADE))
   for i = 0, math.min(n, count) - 1 do
      local offset = (if reverse then n - 1 - i else i) * 8
      local gain = 0.5 - 0.5 * cos(math.pi * (i + 0.5) / count)
      write(left, offset, read(left, offset) * gain)
      if right then write(right, offset, read(right, offset) * gain) end
   end
end

local function fade(sound, attack, release)
   local left, right = sound, nil
   if type(sound) == "table" then left, right = sound[1], sound[2] end
   edge(left, right, attack, false)
   edge(left, right, release, true)
   return sound
end

local function strike(t, tau, start, attack)
   local elapsed = math.max(t - (start or 0), 0)
   return math.min(elapsed / (attack or MIN_FADE), 1) * exp(-elapsed / tau)
end

local function struck(sound, tau, attack)
   for i = 0, length(sound) - 1 do
      write(sound, i * 8, read(sound, i * 8) * strike(i / SR, tau, 0, attack))
   end
   return sound
end

-- Integrate instantaneous pitch with the first sample at phase zero.
local function falling(count, low, drop, glide, tau, attack)
   local out = mono(count)
   local sum = 0
   for i = 0, count - 1 do
      local t = i / SR
      sum += low + drop * exp(-t / glide)
      local angle = TAU * (sum - (low + drop)) / SR
      write(out, i * 8, sin(angle) * strike(t, tau, 0, attack))
   end
   return out
end

local function stereo(mid, side)
   for j = 0, buffer.len(mid) - 8, 8 do
      local m, s = read(mid, j), read(side, j)
      write(mid, j, m + s)
      write(side, j, m - s)
   end
   return { mid, side }
end

-- Drums
V.kick_voice = cached(function()
   local n = samples(0.3)
   local body = falling(n, tonic, 160 - tonic, 0.03, 0.1)
   local click = struck(band(A.rng("kick"):noise(n), 500, 10000), 0.006)
   for j = 0, buffer.len(body) - 8, 8 do
      write(body, j, math.tanh(1.6 * read(body, j)) + 0.45 * read(click, j))
   end
   return unit(fade(body, MIN_FADE, 0.05))
end)

V.clap_voice = cached(function()
   local n, stream = samples(0.3), A.rng("clap")
   local mid = band(stream:noise(n), 700, 4200)
   local side = band(stream:noise(n), 2000, 6500)
   for i = 0, n - 1 do
      local t = i / SR
      local bursts = strike(t, 0.006) + strike(t, 0.006, 0.011) + strike(t, 0.006, 0.022)
      local gain = bursts + strike(t, 0.08, 0.033)
      write(mid, i * 8, read(mid, i * 8) * gain)
      write(side, i * 8, read(side, i * 8) * gain * 0.4)
   end
   return unit(fade(stereo(mid, side), MIN_FADE, 0.03))
end)

-- Six inharmonic, band-limited square waves give the cymbals their clang.
V.metal = cached(function(count)
   local out = mono(count)
   for _, freq in { 205.3, 304.4, 369.6, 522.7, 540, 800 } do
      local levels = table.create(math.ceil(20000 / freq) - 1, 0)
      for k = 1, #levels, 2 do levels[k] = 1 / k end
      A.mix(out, A.partials(count, freq, levels), 0)
   end
   return out
end)

local hatClang = cached(function(count)
   return unit(band(V.metal(count), 4500, 10500))
end)

V.hat_voice = cached(function(tau, seconds, variant, attack)
   local n = samples(seconds)
   local hiss = unit(band(A.rng("hat" .. variant):noise(n), 4500, 10500))
   A.mix(hiss, hatClang(n), 0, 0.6)
   return unit(fade(struck(hiss, tau, attack), attack, 0.012))
end)

V.shaker_voice = cached(function(variant)
   local hiss = band(A.rng("shaker" .. variant):noise(samples(0.1)), 3500, 9000)
   return unit(fade(struck(hiss, 0.022, 0.012), 0.004, 0.02))
end)

V.ride_voice = cached(function()
   local n = samples(0.5)
   local clang = unit(band(V.metal(n), 3500, 9000))
   local hiss = unit(A.filter(A.rng("ride"):noise(n), "highpass", 8000))
   A.mix(clang, hiss, 0, 0.3)
   return unit(fade(struck(clang, 0.14), MIN_FADE, 0.05))
end)

V.crash_voice = cached(function()
   local n, stream = samples(2), A.rng("crash")
   local mid = unit(band(stream:noise(n), 3000, 9500))
   A.mix(mid, unit(A.filter(V.metal(n), "highpass", 3000)), 0, 0.5)
   local side = unit(band(stream:noise(n), 4000, 11000))
   struck(mid, 0.5)
   A.mul(struck(side, 0.5), 0.4)
   return unit(fade(stereo(mid, side), MIN_FADE, 0.3))
end)

V.snare_voice = cached(function()
   local n = samples(0.22)
   local body = falling(n, 185, 70, 0.02, 0.05)
   local rattle = struck(band(A.rng("snare"):noise(n), 1200, 6500), 0.07)
   A.mix(rattle, body, 0, 0.7)
   return unit(fade(rattle, MIN_FADE, 0.03))
end)

V.drum_voice = cached(function(midi, tau)
   local n, freq = samples(tau * 3.5), V.hz(midi)
   local body = falling(n, freq, 0.5 * freq, tau / 4, tau)
   local slap = A.filter(A.rng("drum"):noise(n), "highpass", 1500)
   A.mix(body, struck(slap, 0.004), 0, 0.15)
   return unit(fade(body, MIN_FADE, tau))
end)

-- Harmonic instruments
local function harmonics(last)
   local levels = table.create(last)
   for k = 1, last do levels[k] = 1 / k end
   return levels
end

-- Both detuned hammers share a scatter pattern, independent of velocity.
local hammer = cached(function(midi, count)
   local stream = A.rng("keys" .. midi)
   local levels = harmonics(math.floor(7000 / V.hz(midi)))
   levels[1] = 0
   local scatter = table.create(#levels, 0)
   for k = 2, #levels do scatter[k] = stream:uniform(0, TAU) end
   return {
      A.partials(count, V.hz(midi - 0.03), levels, scatter, 0.5),
      A.partials(count, V.hz(midi + 0.03), levels, scatter, 0.5),
   }
end)

local function tine(angle, bodyMod, tineMod, decay, impact)
   local body = sin(angle + bodyMod * sin(angle))
   local bell = sin(angle + tineMod * sin(14 * angle))
   return body + impact + 0.8 * bell * decay
end

V.keys_note = cached(function(midi, gate, accent, cutoff)
   local count, velocity = gate + samples(0.09), accent / 9
   local bright = math.min(count, SR)
   local noise = hammer(midi, bright)
   local left, right = mono(count), mono(count)
   local a, b = TAU * V.hz(midi - 0.03), TAU * V.hz(midi + 0.03)
   local tau = 1.4 * math.sqrt(220 / V.hz(midi))
   for i = 0, count - 1 do
      local t, j = i / SR, i * 8
      local decay = exp(-t / 0.3)
      local bodyMod = 0.35 + 1.5 * velocity * decay
      local tineMod = 0.9 * velocity * exp(-t / 0.07)
      local l = tine(a * t, bodyMod, tineMod, decay, if i < bright then velocity * read(noise[1], j) else 0)
      local r = tine(b * t, bodyMod, tineMod, decay, if i < bright then velocity * read(noise[2], j) else 0)
      local gain = exp(-t / tau) * (0.5 + 0.5 * velocity)
      write(left, j, (l + 0.35 * r) * gain)
      write(right, j, (r + 0.35 * l) * gain)
   end
   if cutoff < 16000 then
      left = A.filter(left, "lowpass", cutoff)
      right = A.filter(right, "lowpass", cutoff)
   end
   return fade({ left, right }, 0.003, 0.09)
end)

V.mallet_note = cached(function(midi)
   local n, freq = samples(0.7), V.hz(midi)
   local stretch = math.sqrt(440 / freq)
   local out = A.filter(A.rng("mallet"):noise(n), "lowpass", 1200)
   for i = 0, n - 1 do
      local t = i / SR
      local angle = TAU * freq * t
      local tone = sin(angle) * strike(t, 0.16 * stretch)
         + 0.5 * sin(4 * angle) * strike(t, 0.07 * stretch)
         + 0.2 * sin(10 * angle) * strike(t, 0.02 * stretch)
      write(out, i * 8, tone + read(out, i * 8) * strike(t, 0.004) * 0.3)
   end
   return unit(fade(out, MIN_FADE, 0.05))
end)

V.pluck_note = cached(function(midi)
   local tone = A.partials(samples(0.5), V.hz(midi), harmonics(8), nil, 0.12)
   return unit(fade(struck(tone, 0.3), MIN_FADE, 0.05))
end)

V.bass_note = cached(function(midi, count)
   local n, freq = count + samples(0.02), V.hz(midi)
   local cutoff = mono(n)
   for i = 0, n - 1 do
      write(cutoff, i * 8, 220 + 1400 * exp(-(i / SR) / 0.08))
   end
   local saw = A.partials(n, freq, harmonics(math.floor(3000 / freq)), nil, nil, cutoff)
   for i = 0, n - 1 do
      local t = i / SR
      local tone = 0.8 * read(saw, i * 8) + 0.5 * sin(TAU * freq * t)
      write(saw, i * 8, math.tanh(1.2 * tone * exp(-t / 0.4)))
   end
   return fade(saw, 0.004, 0.02)
end)

V.pad_chord = cached(function(notes, count, name)
   local stream = A.rng("pad" .. name)
   local left, right = mono(count), mono(count)
   local levels = { 1, 0.5, 0.25, 0.12 }
   local gain = math.sqrt(2) / #notes
   for _, midi in notes do
      for step = -1, 1 do
         local phase = stream:uniform(0, TAU)
         local phases = { phase, 2 * phase, 3 * phase, 4 * phase }
         local voice = A.partials(count, V.hz(midi + step * 0.07), levels, phases)
         local pan = (step * 0.8 + 1) * math.pi / 4
         A.mix(left, voice, 0, gain * cos(pan))
         A.mix(right, voice, 0, gain * sin(pan))
      end
   end
   return fade({ A.filter(left, "highpass", 250), A.filter(right, "highpass", 250) }, 0.35, 0.6)
end)

V.sub_voice = cached(function(seconds, tau)
   return fade(falling(samples(seconds), tonic, tonic, 0.12, tau, 0.006), 0.006, 0.2)
end)

-- Draw interleaved mid/left/right triples from a single stream.
local function wideNoise(count, stream, width, divisor)
   local raw = stream:noise(count * 3)
   local left, right = mono(count), mono(count)
   for i = 0, count - 1 do
      local j = i * 24
      local mid = read(raw, j)
      write(left, i * 8, (mid + width * read(raw, j + 8)) / divisor)
      write(right, i * 8, (mid + width * read(raw, j + 16)) / divisor)
   end
   return { left, right }
end

function V.hiss(count, name)
   return wideNoise(count, A.rng(name), 1, math.sqrt(2))
end

function V.swell_voice(count, name)
   local out = V.hiss(count, name)
   for side = 1, 2 do out[side] = band(out[side], 2500, 9000) end
   local last = math.max(count - 1, 1)
   for i = 0, count - 1 do
      local gain = (i / last) ^ 3
      write(out[1], i * 8, read(out[1], i * 8) * gain)
      write(out[2], i * 8, read(out[2], i * 8) * gain)
   end
   return fade(out, 0.01, 0.004)
end

local function sweepPair(sound, cutoff, octaves, envelope)
   for side = 1, 2 do
      sound[side] = A.sweep(sound[side], cutoff, octaves)
      A.mul(sound[side], envelope)
   end
   return sound
end

function V.riser_voice(count, name)
   local cutoff, envelope = mono(count), mono(count)
   local last = math.max(count - 1, 1)
   for i = 0, count - 1 do
      local progress = i / last
      write(cutoff, i * 8, 400 * (7500 / 400) ^ progress)
      write(envelope, i * 8, progress ^ 1.5)
   end
   return fade(sweepPair(V.hiss(count, name), cutoff, 1.5, envelope), 0.01, 0.004)
end

-- UI foley. Only the whip has a cue point after its first sample.
local sounds = {}

function sounds.tap(cue, chord, grid, stream)
   local n = samples(0.05)
   local freq = stream:uniform(600, 900)
   local out = unit(struck(band(stream:noise(n), 2500, 6000), 0.003))
   for i = 0, n - 1 do
      local t = i / SR
      local click = sin(TAU * freq * t) * strike(t, 0.007)
      write(out, i * 8, click + 0.12 * read(out, i * 8))
   end
   local accent = if cue.beat % 1 < 1e-6 then 0
      elseif cue.beat % 0.5 < 1e-6 then -1
      elseif cue.beat % 0.25 < 1e-6 then -2
      else -4
   local level = stream:uniform(-1.5, 1.5) + accent
   A.mul(unit(fade(out)), 10 ^ (level / 20))
   return out
end

function sounds.enter(cue, chord, grid, stream)
   local n = samples(0.12)
   local out = mono(n)
   for _, press in { { 0, 1000, 1 }, { 0.06, 1350, 0.55 } } do
      local start, freq, level = press[1], press[2], press[3]
      local noise = unit(band(stream:noise(n), 3000, 7000))
      for i = samples(start), n - 1 do
         local t = i / SR
         local body = sin(TAU * freq * (t - start)) * strike(t, 0.008, start)
         local tick = read(noise, i * 8) * strike(t, 0.004, start) * 0.3
         write(out, i * 8, read(out, i * 8) + level * (body + tick))
      end
   end
   return unit(fade(out))
end

function sounds.send(cue, chord, grid, stream)
   local n, freq = samples(0.22), V.hz(V.note("D4"))
   local out = unit(band(stream:noise(n), 1000, 3000))
   local sum = 0
   for i = 0, n - 1 do
      local t = i / SR
      sum += freq * 2 ^ math.min(t / 0.16, 1)
      local tone = sin(TAU * (sum - freq) / SR)
      local breath = read(out, i * 8) * 0.15
      write(out, i * 8, (tone + breath) * sin(math.pi * (i / (n - 1)) ^ 0.8) ^ 2)
   end
   return unit(fade(out, 0.004, 0.02))
end

function sounds.pop()
   local n, pitch = samples(0.32), V.hz(V.note("D6"))
   local out = mono(n)
   local sum, overtone = 0, 0
   for i = 0, n - 1 do
      local t = i / SR
      local freq = pitch * (1 - 0.11 * (1 - exp(-t / 0.05)))
      sum += freq
      overtone += freq * 2.76
      local glass = sin(TAU * (sum - pitch) / SR)
         + 0.25 * sin(TAU * (overtone - pitch * 2.76) / SR) * exp(-t / 0.02)
      write(out, i * 8, glass * strike(t, 0.06))
   end
   return unit(fade(out, MIN_FADE, 0.05))
end

function sounds.tick()
   local n, freq = samples(0.07), V.hz(V.note("B5"))
   local out = mono(n)
   for i = 0, n - 1 do
      local t = i / SR
      local angle = TAU * freq * t
      local block = sin(angle) + 0.5 * sin(2.6 * angle) * exp(-t / 0.004)
      write(out, i * 8, block * strike(t, 0.012))
   end
   return unit(fade(out, MIN_FADE, 0.01))
end

function sounds.lift(cue, chord, grid, stream)
   local n = samples(0.25)
   local cutoff = mono(n)
   for i = 0, n - 1 do
      write(cutoff, i * 8, 900 * (7000 / 900) ^ (i / (n - 1)))
   end
   local air = A.sweep(stream:noise(n), cutoff, 1.2)
   for i = 0, n - 1 do
      write(air, i * 8, read(air, i * 8) * sin(math.pi * (i / (n - 1)) ^ 1.6) ^ 2)
   end
   local pluck = V.pluck_note(chord.root + 19)
   local out = mono(math.max(n, length(pluck)))
   buffer.copy(out, 0, unit(fade(air, 0.01, 0.01)))
   A.mix(out, pluck, 0, 0.4)
   return unit(out)
end

function sounds.land(cue, chord)
   local blip = V.pluck_note(chord.root)
   local thud = falling(length(blip), 70, 50, 0.03, 0.07, 0.004)
   A.mix(thud, blip, 0, 0.3)
   return unit(fade(thud, 0.004, 0.05))
end

function sounds.fail()
   local n = samples(0.34)
   local out = mono(n)
   for _, tone in { { 0, "G3", 1 }, { 0.12, "F#3", 0.85 } } do
      local start, freq, level = tone[1], V.hz(V.note(tone[2])), tone[3]
      for i = samples(start), n - 1 do
         local t = i / SR
         local angle = TAU * freq * (t - start)
         local hollow = sin(angle) + 0.3 * sin(3 * angle) + 0.12 * sin(5 * angle)
         write(out, i * 8, read(out, i * 8) + level * hollow * strike(t, 0.08, start, 0.004))
      end
   end
   return unit(fade(A.filter(out, "lowpass", 1500), 0.004, 0.05))
end

local function bell(out, name, start, tau)
   local midi = V.note(name)
   local a, b = TAU * V.hz(midi), TAU * V.hz(midi + 0.09)
   for i = samples(start), length(out) - 1 do
      local t = i / SR
      local x, y = a * (t - start), b * (t - start)
      local second, fourth = 0.4 * exp(-t / 0.15), 0.15 * exp(-t / 0.06)
      local main = sin(x) + second * sin(2 * x) + fourth * sin(4 * x)
      local twin = sin(y) + second * sin(2 * y) + fourth * sin(4 * y)
      write(out, i * 8, read(out, i * 8) + (main + twin) * strike(t, tau, start))
   end
end

function sounds.pass()
   local chime = mono(samples(1.2))
   bell(chime, "D6", 0, 0.3)
   bell(chime, "G6", 0.09, 0.4)
   return unit(fade(chime, MIN_FADE, 0.2))
end

function sounds.notify()
   local ding = mono(samples(0.8))
   bell(ding, "B5", 0, 0.14)
   bell(ding, "E6", 0.13, 0.2)
   return unit(fade(ding, MIN_FADE, 0.1))
end

function sounds.whip(cue, chord, grid, stream)
   local n = math.max(grid.sample(cue.dur), samples(0.05))
   local peak = round(n * 0.7)
   local cutoff, envelope = mono(n), mono(n)
   for i = 0, peak - 1 do
      local rise = i / peak
      write(cutoff, i * 8, 500 * 12 ^ rise)
      write(envelope, i * 8, rise ^ 2.5)
   end
   for i = peak, n - 1 do
      local fall = (i - peak) / (n - peak)
      write(cutoff, i * 8, 6000 * 4 ^ -fall)
      write(envelope, i * 8, (1 - fall) ^ 2)
   end
   local swoosh = sweepPair(wideNoise(n, stream, 0.5, 1), cutoff, 1.2, envelope)
   return unit(fade(swoosh, 0.005, 0.005)), peak
end

function sounds.hit(cue, chord, grid, stream)
   local n = samples(2)
   local boom = falling(n, tonic, 70, 0.06, 0.45, 0.004)
   local burst = unit(A.filter(stream:noise(n), "lowpass", 2500))
   A.mix(boom, struck(burst, 0.06), 0, 0.5)
   return unit(fade(boom, 0.004, 0.3))
end

function V.sound(cue, chord, grid, stream)
   local sound, anchor = sounds[cue.kind](cue, chord, grid, stream)
   return sound, anchor or 0
end

return V
