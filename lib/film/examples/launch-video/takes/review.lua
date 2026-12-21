-- Review the working-tree diff, stage, commit and inspect the new graph row.
local G = film.include('grid.lua')
local S = film.include('story.lua')

local AUTHOR = "git config user.name 'Ada Okafor' && git config user.email ada@sterna.dev && git config commit.gpgsign false"
-- Date the Git block's own commit before it returns to the graph.
local HOOK = `printf '%s\\n' '#!/bin/sh' '[ -n "$DATED" ] || DATED=1 GIT_COMMITTER_DATE={S.FIX_DATE} git commit -q --amend --no-edit --date={S.FIX_DATE}' > .git/hooks/post-commit`
   .. ' && chmod +x .git/hooks/post-commit'

local function pull(y, from, to)
   return { `down {from} {y}`, `move {(from + to) / 2} {y}`, `move {to} {y}`, `up {to} {y}`, 'move 400 600' }
end

local ROOMY, NARROW = 680, 740
local OPEN = G.concat(
   'key Alt+Meta+g', 'git wait', 'zoom', 'git wait', 'git select wip', 'git wait',
   pull(138, 190, 112), 'git diff', 'git wait', pull(300, ROOMY, NARROW), 'wait 600'
)

-- Wait in the shell under the block, then let the block read the change and settle.
local function landed(test)
   local command = `until {test}; do sleep 0.02; done; sleep 0.5; clear`
   return { 'focus prev', 'run ' .. G.quote(command) .. ' done', 'focus next', 'zoom', 'git wait', 'wait 600' }
end

local function timestamp(date)
   local year, month, day, hour, min, sec = date:match('^(%d+)%-(%d+)%-(%d+)T(%d+):(%d+):(%d+)Z$')
   return os.time({
      year = tonumber(year), month = tonumber(month), day = tonumber(day),
      hour = tonumber(hour), min = tonumber(min), sec = tonumber(sec),
   })
end

local STAGED = '! git diff --cached --quiet'
local COMMITTED = 'git log -1 --format=%ct%s | grep -qxF ' .. G.quote(timestamp(S.FIX_DATE) .. S.FIX_SUBJECT)

local function take()
   local shot = G.take('review', { size = S.DESK })
   shot:before(S.desk('fixed'), 'run ' .. G.quote(`{AUTHOR} && {HOOK}; clear`) .. ' done', 'ready', OPEN)
   shot:key(2, 's'):sync(2, landed(STAGED)):cue(2, 'tick')
   shot:key(4, 'c')
   shot:type(4.5, S.FIX_SUBJECT, 8)
   -- With the diff gone the inspector has room for the commit detail again.
   shot:key(10, 'Meta+Enter'):sync(10, landed(COMMITTED), pull(300, NARROW, ROOMY)):cue(10, 'enter')
   shot:key(12, 'ArrowDown'):sync(12, 'git wait'):cue(12, 'tick')
   shot:track('diff', '.kd-space')
      :track('removed', '.kd-r.del')
      :track('added', '.kd-r.add', 'all')
      :track('changes', '.ki-scroll')
      :track('file', '.ki-file')
      :track('staged', '.ki-file')
      :track('message', '.ki-cm-sum')
      :track('commit', '.ki-commit')
      :track('graph', '.kg-rows')
      :track('head', '.kg-row')
      :track('detail', '.gb-inspector')
   return shot:finish(16)
end

local function staged()
   local command = `{AUTHOR}; GIT_COMMITTER_DATE={S.FIX_DATE} git commit -qam {G.quote(S.FIX_SUBJECT)} --date={S.FIX_DATE}; clear`
   return {
      'run ' .. G.quote(command) .. ' done', 'ready',
      'key Alt+Meta+g', 'git wait', 'zoom', 'git wait', 'git select 0', 'git wait',
   }
end

return { take = take, staged = staged }
