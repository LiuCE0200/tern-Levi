-- Measure the written PCM, not the floating-point mix. All spans are in
-- samples, inclusive at the start and exclusive at the end.
local h = film.host
local A = h.audio
local SR = 48000
local TARGET, CEILING = -14, -1
local format = string.format
local log10 = math.log10

local K_WEIGHTING = {
   {1.53512485958697, -2.69169618940638, 1.19839281085285, 1, -1.69065929318241, 0.73248077421585},
   {1, -2, 1, 1, -1.99004745483398, 0.99007225036621},
}
local BANDS = {30, 60, 120, 500, 2000, 6000, 16000}

local function loudness(energy, count)
   return -0.691 + 10 * log10(energy / count + 1e-12)
end

local function span(plan, section)
   return plan.grid.sample(section.start), plan.grid.sample(section.finish)
end

local function beatLoudness(plan, weighted)
   local beats = table.create(#plan.bars * 4)
   local first = 0
   for i = 1, #plan.bars * 4 do
      local last = plan.grid.sample(i)
      beats[i] = loudness(weighted:energy(first, last), last - first)
      first = last
   end
   return beats
end

-- Three seconds, advancing a tenth of a second each time. Reuse the
-- overlapping part of the window instead of summing it thirty times.
local function shortTermMax(weighted, first, last)
   local size, hop = math.min(3 * SR, last - first), SR / 10
   local sum = weighted:energy(first, first + size)
   local peak = sum
   for at = first, last - size - hop, hop do
      sum += weighted:energy(at + size, at + size + hop) - weighted:energy(at, at + hop)
      peak = math.max(peak, sum)
   end
   return loudness(peak, size)
end

local function grooves(plan, left, right)
   local spans, count = {}, 0
   for _, section in plan.sections do
      if section.kind == 'groove' then
         local first, last = span(plan, section)
         table.insert(spans, {first, last - first})
         count += last - first
      end
   end
   if count == 0 or count == plan.length then return left, right end
   local function join(channel)
      local out, at = buffer.create(count * 8), 0
      for _, part in spans do
         buffer.copy(out, at * 8, channel, part[1] * 8, part[2] * 8)
         at += part[2]
      end
      return out
   end
   return join(left), join(right)
end

-- Fit a line in log frequency to the third-octave mean power densities.
local function spectralTilt(signal)
   local density, size = signal:welch(16384)
   local steps = math.ceil(3 * math.log(10000 / 60) / math.log(2))
   local levels, mean = {}, 0
   for i = 0, steps do
      local centre = 60 * 2 ^ (i / 3)
      local first = math.ceil(centre * 2 ^ (-1 / 6) * size / SR)
      local last = math.ceil(centre * 2 ^ (1 / 6) * size / SR)
      local power = 0
      for k = first, last - 1 do power += density[k + 1] end
      local level = 10 * log10(power / (last - first))
      table.insert(levels, level)
      mean += level
   end
   mean /= #levels
   local xy, xx = 0, 0
   for i, level in levels do
      local x = (i - 1 - steps / 2) / 3
      xy += x * (level - mean)
      xx += x * x
   end
   local slope = xy / xx
   local errorPower = 0
   for i, level in levels do
      local fitted = mean + slope * (i - 1 - steps / 2) / 3
      errorPower += (level - fitted) ^ 2
   end
   return slope, math.sqrt(errorPower / #levels)
end

local function spectralMetrics(plan, left, right, audio)
   local l, r = grooves(plan, left, right)
   local signal = if l == left then audio else A.analysis(l, r)
   local slope, misfit = spectralTilt(signal)
   local power = signal:bands(0, buffer.len(l) / 8, {0, 45, 90, SR})
   local share = 10 * log10(power[2] / (power[1] + power[2] + power[3]))
   local low = A.analysis(A.filter(l, 'lowpass', 120, 8), A.filter(r, 'lowpass', 120, 8))
   return slope, misfit, share, 10 * log10(low:side_ratio() + 1e-15)
end

local function kickOffset(session)
   if #session.groove_kicks == 0 then return 0 end
   local M = film.include('mix.lua')
   local V = film.include('voices.lua')
   local solo = M.render({plan = session.plan, stems = {kick = session.stems.kick}, kicks = session.kicks})
   local template = buffer.create(0.03 * SR * 8)
   buffer.copy(template, 0, M.master_eq(V.kick_voice()), 0, buffer.len(template))
   local signal = A.analysis(solo[1], solo[2])
   local worst = 0
   for _, offset in signal:offsets(template, session.groove_kicks, 48) do
      worst = math.max(worst, math.abs(offset))
   end
   return worst
end

local function cueError(session)
   local plan, worst = session.plan, 0
   for _, pair in session.placed do
      local expected = A.beat_sample(plan.cues[pair[1]].beat, plan.grid.bpm)
      worst = math.max(worst, math.abs(expected - pair[2]))
   end
   return worst
end

local function printSections(plan, audio, weighted)
   local function row(name, label, range, cells)
      local widths = {-9, -14, 8, 7, 8, 7, 6}
      local fields = {name, label, range, table.unpack(cells)}
      for i, text in fields do
         local width = widths[i] or 10
         local pad = string.rep(' ', math.max(0, math.abs(width) - utf8.len(text)))
         fields[i] = if width < 0 then text .. pad else pad .. text
      end
      h.log(table.concat(fields))
   end
   h.log('')
   row('section', 'kind', 'beats', {'LUFS', 'ST max', 'crest', 'corr', 'sub', 'bass', 'low-mid', 'mid', 'presence', 'air'})
   local groups, order = {}, {}
   for _, section in plan.sections do
      local first, last = span(plan, section)
      local m = audio:measure(first, last)
      local crest = 20 * log10(m.peak / math.sqrt(m.ms + 1e-15) + 1e-15)
      local energy = weighted:energy(first, last)
      local cells = {
         format('%.1f', loudness(energy, last - first)),
         format('%.1f', shortTermMax(weighted, first, last)),
         format('%.1f', crest), format('%.2f', m.corr),
      }
      for _, power in audio:bands(first, last, BANDS) do
         table.insert(cells, format('%.1f', 10 * log10(power + 1e-15)))
      end
      row(section.name, section.label, format('%g–%g', section.start, section.finish), cells)
      if (section.kind == 'intro' or section.kind == 'groove') and not section.thin then
         local group = groups[section.label]
         if not group then
            group = {energy = 0, count = 0}
            groups[section.label] = group
            table.insert(order, section.label)
         end
         group.energy += energy
         group.count += last - first
      end
   end
   local arc = {}
   for _, label in order do
      local group = groups[label]
      table.insert(arc, format('%s %.1f', label, loudness(group.energy, group.count)))
   end
   h.log('\nenergy arc      ' .. table.concat(arc, ' | ') .. '  (LUFS)')
end

local function printCurves(plan, beats)
   for _, section in plan.sections do
      if section.kind == 'build' or section.kind == 'outro' then
         local curve = {}
         for bar = section.start, section.finish - 4, 4 do
            local power = 0
            for i = 1, 4 do power += 10 ^ (beats[bar + i] / 10) end
            table.insert(curve, format('%.1f', 10 * log10(power / 4)))
         end
         h.log(format("%s %-9s %s  (LUFS per bar)", section.kind, "'" .. section.name .. "'", table.concat(curve, ' → ')))
      end
   end
end

local function tickStep(range, count)
   local unit = 10 ^ math.floor(log10(range / count))
   for _, step in {1, 2, 2.5, 5, 10} do
      if step * unit * count >= range then return step * unit end
   end
   return unit * 10
end

-- The two axes share a time scale, including the tail. The frequency edges
-- are fractional FFT bins; each row integrates the actual covered power.
local function draw(plan, audio, beats, picture)
   local left, width, top, height = 92, 1856, 60, 648
   local lower, depth = 724, 216
   local seconds, spb = plan.length / SR, 60 / plan.grid.bpm
   local function x(time) return left + width * time / seconds end
   local lo, hi = math.huge, -math.huge
   for _, db in beats do lo, hi = math.min(lo, db), math.max(hi, db) end
   lo, hi = math.min(math.max(lo, -60), hi) - 2, hi + 3
   local function y(db) return lower + depth * (hi - math.clamp(db, lo, hi)) / (hi - lo) end
   local elements = {}
   local function box(px, py, w, hgt)
      return format('left:%.3fpx;top:%.3fpx;width:%.3fpx;height:%.3fpx;', px, py, w, hgt)
   end
   local function line(px, py, w, hgt, color)
      table.insert(elements, {style = box(px, py, w, hgt) .. 'background:' .. color})
   end
   local function label(px, py, w, text, style)
      table.insert(elements, {style = box(px, py - 10, w, 20) .. (style or ''), text = text})
   end
   local ticks, grid, trace = '#77777d', '#dbdbdf', '#1f77b4'
   local function tick(py, value)
      label(32, py, left - 42, format('%g', value), 'text-align:right')
      line(left - 6, py, 6, 1, ticks)
   end
   local edges = {}
   for i = 0, 320 do edges[i + 1] = 30 * (20000 / 30) ^ (i / 320) end
   for _, hz in {50, 100, 200, 500, 1000, 2000, 5000, 10000, 20000} do
      tick(top + height * (1 - math.log(hz / 30) / math.log(20000 / 30)), hz)
   end
   local step = tickStep(hi - lo, 6)
   for i = math.ceil(lo / step), math.floor(hi / step) do
      local db = i * step
      line(left, y(db), width, 1, grid)
      tick(y(db), db)
   end
   local period = tickStep(seconds, 10)
   for i = 0, math.floor(seconds / period) do
      local t = i * period
      line(x(t), lower, 1, depth, grid)
      label(x(t) - 32, lower + depth + 14, 64, format('%g', t))
   end
   label(-60, top + height / 2, 160, 'Hz', 'transform:rotate(-90deg)')
   label(-60, lower + depth / 2, 160, 'LUFS per beat', 'transform:rotate(-90deg)')
   label(left, 976, width, 'seconds')
   for _, section in plan.sections do
      local at = x(section.start * spb)
      local w = x(section.finish * spb) - at
      line(at, top, 1, height, 'white')
      line(at, lower, 1, depth, ticks)
      label(at, 21, w, section.name, 'text-align:left;font-size:13px;font-weight:600')
      label(at, 39, w, section.label, 'text-align:left;font-size:12px;color:#55555b')
   end
   line(left, lower + depth, width, 1, ticks)
   for i, db in beats do
      local at, finish, level = x((i - 1) * spb), x(i * spb), y(db)
      line(at, level - 1, finish - at, 2, trace)
      if i > 1 then
         local prev = y(beats[i - 1])
         line(at - 1, math.min(prev, level) - 1, 2, math.abs(prev - level) + 2, trace)
      end
   end
   audio:spectrogram(picture, {
      width = 1980, height = 990, columns = width, size = 4096, hop = 1024, edges = edges, depth = 70,
      -- Magma, from the noise floor to the strongest log-frequency cell.
      palette = {
         0x000004, 0x0b0924, 0x1d1147, 0x341069, 0x51127c, 0x6a1c81, 0x832681, 0x9c2e7f,
         0xb73779, 0xd3436e, 0xe75263, 0xf66e5c, 0xfc8961, 0xfea772, 0xfec287, 0xfddf9f, 0xfcfdbf,
      },
      css = [[
         body { margin: 0; background: white; color: #242426; font: 400 15px/20px Geist; }
         div { position: absolute; text-align: center; white-space: pre; font-variant-numeric: tabular-nums; }
      ]],
      plot = box(left, top, width, height), elements = elements,
   })
end

local function verdict(ok) return if ok then 'ok' else 'FAIL' end
local function row(label, text, ...)
   h.log(format('%-15s ', label) .. format(text, ...))
end

local function report(session, master, path)
   local plan = session.plan
   local worstKick, worstCue = kickOffset(session), cueError(session)
   local left, right = A.read_pcm24(h.read(path, 44))
   assert(buffer.len(left) == buffer.len(master[1]), 'incomplete PCM_24 audio')
   local audio = A.analysis(left, right)
   local measured = audio:measure(0, plan.length)
   local integrated = A.loudness(left, right)
   local peak = 20 * log10(A.true_peak(left, right))
   local slope, misfit, share, side = spectralMetrics(plan, left, right, audio)
   local weighted = A.analysis(A.sos(left, K_WEIGHTING), A.sos(right, K_WEIGHTING))
   local beats = beatLoudness(plan, weighted)
   local picture = path:gsub('([^/])%.[^./]+$', '%1') .. '.png'
   draw(plan, audio, beats, picture)

   row('file', '%s', path)
   row('duration', '%.3f s  (%d samples, %d Hz, 2 ch, PCM_24)', plan.length / SR, plan.length, SR)
   row('integrated', '%+.2f LUFS  (target %.1f ± 0.5)  %s', integrated, TARGET, verdict(math.abs(integrated - TARGET) <= 0.5))
   row('true peak', '%+.2f dBTP  (4× oversampled, limit %.1f)  %s', peak, CEILING, verdict(peak <= CEILING))
   row('sample peak', '%+.2f dBFS', 20 * log10(measured.peak))
   row('dc offset', 'L %+.6f  R %+.6f', measured.left, measured.right)
   row('max jump', '%.3f FS at %.3f s  (limit 0.25)  %s', measured.jump, measured.at / SR, verdict(measured.jump < 0.25))
   row('spectral tilt', '%+.2f dB/oct over 60 Hz–10 kHz in grooves, %.1f dB rms off the line  (target -5.2)', slope, misfit)
   row('low end', '45–90 Hz holds %+.1f dB of groove power; side under 120 Hz at %+.1f dB vs mid', share, side)
   row('kick grid', '%d groove kicks, worst offset %d samples  %s', #session.groove_kicks, worstKick, verdict(worstKick <= 1))
   row('', '(matched filter on a kick-only render through the same mix and master chain)')
   row('cue placement', '%d cues, worst error %d samples  %s', #session.placed, worstCue, verdict(worstCue == 0))
   printSections(plan, audio, weighted)
   printCurves(plan, beats)
   row('spectrogram', '%s', picture)
end

return {report = report}
