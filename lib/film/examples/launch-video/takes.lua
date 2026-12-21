-- The edits share a story up to the board. Each cut chooses its ending
-- and can supply its own actors for those takes.
local G = film.include('grid.lua')
local S = film.include('story.lua')
local common = {'tui', 'agent', 'antigravity', 'claude', 'codex', 'green', 'find', 'review', 'verify', 'board'}
local providers = {claude = true, codex = true, antigravity = true}

local function cast(ending, actors)
   local names = G.concat(common, ending)

   local function prepare(name, tools)
      assert(table.find(names, name), `no take {name}: choose {table.concat(names, ', ')}`)
      local actor
      if actors and actors[name] then
         actor = actors[name]
      elseif providers[name] then
         actor = film.include('takes/lockups.lua')[name]
      else
         actor = film.include(`takes/{name}.lua`).take
      end
      S.props()
      return actor(tools):build(S.SCRATCH_DIR)
   end
   return {names = names, prepare = prepare}
end

return {cast = cast}
