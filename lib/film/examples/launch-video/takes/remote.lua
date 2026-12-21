-- Add devbox through the host dialog, then drive its shared display over loopback.
local G = film.include('grid.lua')
local S = film.include('story.lua')

local HOST = 'devbox'
local USER = 'ada'
local TYPED = 'tern'
local FROM, TO = { 1030, 400 }, { 560, 300 }

local function take()
   local shot = G.take('remote', { size = S.DESK })
   shot:before(S.desk('committed'), `remote peers {HOST} build-01 gpu-box`, 'move 700 640')
   shot:key(0, 'Ctrl+Meta+n'):cue(0, 'pop')
   shot:type(0.25, HOST, 8)
   shot:key(1, 'Tab'):cue(1, 'tap')
   shot:type(1.125, USER, 8)
   shot:sync(1.5, `remote stage {USER}@{HOST}`):cue(1.5, 'enter')
   -- Replace the connecting host with the attached daemon before Enter closes the dialog.
   shot:sync(2, `remote loopback {USER}@{HOST}`, 'ready', 'run "cd && clear"', 'ready', `remote disconnect {HOST}`, 'wait 6000')
      :key(2, 'Enter'):cue(2, 'land')
   shot:sync(3, 'wait 4000', 'screen open', 'resize-pane left', 'resize-pane left', 'screen quality lossless', 'screen wait'):cue(3, 'pop')

   -- The display draws its pointer locally. Each key needs a fresh frame from the host.
   local frames = G.BEAT * G.FPS / 1000
   local first, last = math.round(3.1 * frames), math.round(3.5 * frames)
   for frame = first + 1, last do
      local t = G.ease((frame - first) / (last - first))
      local x = FROM[1] + (TO[1] - FROM[1]) * t
      local y = FROM[2] + (TO[2] - FROM[2]) * t
      shot:at(frame / frames, string.format('move %.1f %.1f', x, y))
   end
   for i = 1, #TYPED do
      local frame = math.round((3.5 + (i - 1) / 8) * frames)
      shot:sync(frame / frames, 'screen type ' .. G.quote(TYPED:sub(i, i)), 'screen wait')
   end
   shot:cue(3.5, 'tap'):cue(3.75, 'tap')
   shot:track('dialog', '.tn-host-dialog')
      :track('row', '.tn-hd-peer')
      :track('host', '#tn-host-tab')
      :track('toast', '.toast')
      :track('screen', '.tn-pane.screen')
      :track('display', '.sc-canvas')
      :track('status', '.sc-status')
   return shot:finish(4)
end

return { take = take }
