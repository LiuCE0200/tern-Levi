-- The only provider in the recording home. omp runs the actual tools; only the
-- chat completions and the output of the prop commands are scripted.
local h = film.host
local S = film.include('story.lua')
local M = {
   id = 'film/opus-5.5',
   name = 'Opus 5.5',
   prompt = 'cargo test is red. Find out why and fix it.',
   ship = 'Ship it.',
   packed = 'Enumerating objects: 9, done.',
   landed = 'To github.com:arctic/sterna.git',
}

-- Ordered as the agent draws it: the two fixes, the wrong day, the line, the crossing.
local figure = [[<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 560 190" font-size="13">
  <path d="M40 96H520" fill="none" stroke="var(--border)" stroke-dasharray="5 5"/>
  <text x="520" y="88" text-anchor="end" fill="var(--muted)">equator</text>
  <path d="M110 160v-6M280 160v-6M450 160v-6" fill="none" stroke="var(--border)"/>
  <g fill="var(--muted)" text-anchor="middle" font-size="12">
    <text x="110" y="177">day 58</text>
    <text x="280" y="177">59</text>
    <text x="450" y="177">60</text>
  </g>
  <g fill="var(--c1)">
    <circle cx="110" cy="48" r="6"/>
    <circle cx="450" cy="128" r="6"/>
  </g>
  <g fill="currentColor">
    <text x="124" y="44">2.4° N</text>
    <text x="436" y="150" text-anchor="end">1.6° S</text>
  </g>
  <path d="M450 128V96" fill="none" stroke="var(--error)" stroke-width="2" stroke-dasharray="3 4"/>
  <path d="M444 90l12 12M456 90l-12 12" fill="none" stroke="var(--error)" stroke-width="2.5" stroke-linecap="round"/>
  <text x="466" y="116" fill="var(--error)">day 60</text>
  <path d="M110 48L450 128" fill="none" stroke="var(--c1)" stroke-width="2.5"/>
  <circle cx="314" cy="96" r="9" fill="none" stroke="var(--success)" stroke-width="2.5"/>
  <circle cx="314" cy="96" r="3.5" fill="var(--success)"/>
  <text x="314" y="74" text-anchor="middle" fill="var(--success)" font-size="15" font-weight="600">day 59.2</text>
</svg>]]
local explained = [[`equator` returns the next fix, day 60. Interpolate between the two fixes instead:

```svg
]] .. figure .. [[

```

$$
d_{\mathrm{eq}} = 58 + (60 - 58)\,\frac{2.4}{2.4 + 1.6} = 59.2
$$
]]

local test = { name = 'bash', args = { i = 'Running the tests', command = 'cargo test' } }
local edit = table.concat({
   '@@:open src/crossing.rs', '@@:find', '    Some(b.day)', '@@:rep', table.concat(S.FIX, '\n'), '',
}, '\n')
local script = {
   [M.prompt] = {
      { tools = { test } },
      {
         thinking = 'The test wants day 59.2 and got 60.',
         tools = { { name = 'read', args = { i = 'Reading equator', path = 'src/crossing.rs' } } },
      },
      {
         text = explained,
         tools = { { name = 'edit', args = { i = 'Interpolating the crossing', input = edit } } },
      },
      { tools = { test } },
      { text = "Interpolated: day **59.2** for the test's track. All 6 tests pass." },
   },
   [M.ship] = {
      { tools = { { name = 'bash', args = { i = 'Pushing main and its tag', command = 'git push origin main --follow-tags' } } } },
      { text = 'Pushed `main` and tagged **v0.3.0**.' },
   },
   -- omp probes a reasoning model before the first turn.
   ['What is 17 times 23?'] = { { text = '391' } },
}

function M.install(home, port)
   h.write(home .. '/.omp/agent/models.yml', string.format([[providers:
  film:
    baseUrl: http://127.0.0.1:%d/v1
    api: openai-completions
    auth: none
    models:
      - id: opus-5.5
        name: %s
        reasoning: true
        input: [text]
        contextWindow: 200000
        maxTokens: 16384
        cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }
]], port, M.name))
end

local function textOf(message)
   local content = message.content
   if type(content) == 'string' then return content end
   if type(content) ~= 'table' then return '' end
   local pieces = {}
   for _, part in ipairs(content) do
      if type(part.text) == 'string' then table.insert(pieces, part.text) end
   end
   return table.concat(pieces)
end

-- Match the latest user prompt, not the request number. Title requests and the
-- thinking probe can arrive in either order and needn't advance the script.
local function answer(messages)
   local prompt, turn, count = nil, 0, 0
   for _, message in ipairs(messages) do
      if message.role == 'system' or message.role == 'developer' then
         if textOf(message):find('word title', 1, true) then
            return { text = '<title>Equator crossing</title>' }, 1
         end
      else
         count += 1
         if message.role == 'assistant' then
            turn += 1
         elseif message.role == 'user' then
            local text = textOf(message)
            local match
            for key in pairs(script) do
               if (not match or #key > #match) and text:find(key, 1, true) then match = key end
            end
            if match then prompt, turn = match, 1 end
         end
      end
   end
   if not prompt then error('model: unexpected request: ' .. textOf(messages[#messages]):sub(1, 120)) end
   assert(script[prompt][turn], `model: no reply {turn} to "{prompt}"`)
   return script[prompt][turn], count, prompt, turn
end

local function stream(reply, count, id)
   local function chunk(delta, finish, usage)
      return 'data: ' .. h.json({
         id = id, object = 'chat.completion.chunk', created = 1790000000, model = 'demo',
         choices = { { index = 0, delta = delta, finish_reason = finish or h.null } },
         usage = usage,
      }) .. '\n\n'
   end
   local chunks = { chunk({ role = 'assistant', content = '' }) }
   local function words(field, text)
      -- Three words per piece, keeping the whitespace of the Markdown stream.
      local from, n = 1, 0
      for last in text:gmatch('%S+%s*()') do
         n += 1
         if n == 3 or last > #text then
            table.insert(chunks, chunk({ [field] = text:sub(from, last - 1) }))
            from, n = last, 0
         end
      end
   end
   words('reasoning_content', reply.thinking or '')
   words('content', reply.text or '')
   for i, tool in ipairs(reply.tools or {}) do
      local call = {
         index = i - 1, type = 'function', id = `call_{id:sub(-4)}_{i - 1}`,
         ['function'] = { name = tool.name, arguments = h.json(tool.args) },
      }
      table.insert(chunks, chunk({ tool_calls = { call } }))
   end
   local output = (reply.thinking or '') .. (reply.text or '') .. (reply.tools and h.json(reply.tools) or '[]')
   local input, completion = 1200 + 150 * count, math.ceil(utf8.len(output) / 4)
   local usage = { prompt_tokens = input, completion_tokens = completion, total_tokens = input + completion }
   chunks[#chunks] ..= chunk({}, reply.tools and 'tool_calls' or 'stop') .. chunk({}, nil, usage) .. 'data: [DONE]\n\n'
   return { type = 'text/event-stream', chunks = chunks, pace = 45 }
end

function M.start()
   local served, calls = {}, 0
   local server = h.serve(0, function(request)
      local path = request.url:match('^[^?]+')
      if request.method == 'GET' and path:sub(-7) == '/models' then
         return { body = h.json({ object = 'list', data = { { id = 'opus-5.5', object = 'model', owned_by = 'film' } } }) }
      end
      if request.method ~= 'POST' or not path:match('/chat/completions$') then
         return { status = 404, body = 'not found' }
      end
      local reply, count, prompt, turn = answer(h.decode(request.body).messages)
      calls += 1
      if prompt then served[prompt] = turn end
      return stream(reply, count, `chatcmpl-demo-{calls}`)
   end)
   local function finished(prompt, turn)
      return (served[prompt] or 0) >= (turn or #script[prompt])
   end
   return server, finished
end

return M
