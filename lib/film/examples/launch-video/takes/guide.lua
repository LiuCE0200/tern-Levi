-- The checkout’s static guide. The map and worked example come from its fixes.
return { html = [=[
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="color-scheme" content="light">
<title>@title@</title>
<style>
:root { --ink: #112c32; --soft: #5b7370; --line: #e3e0d4; --paper: #faf9f3; --wash: #f1efe5; --teal: #147567; }
* { box-sizing: border-box; }
html, body { height: 100%; margin: 0; overflow: hidden; }
body { display: grid; grid-template: 42px 1fr / 132px 1fr; background: var(--paper); color: var(--ink); font: 13px/1.5 system-ui, sans-serif; -webkit-font-smoothing: antialiased; }
code, pre { font: 11.5px/1.55 ui-monospace, "SF Mono", Menlo, monospace; font-variant-ligatures: none; }
a { color: inherit; text-decoration: none; }
header { grid-column: 1 / 3; display: flex; align-items: center; gap: 20px; padding: 0 20px; border-bottom: 1px solid var(--line); color: var(--soft); }
header .brand { display: flex; align-items: center; gap: 8px; margin-right: auto; color: var(--ink); font-size: 15px; font-weight: 650; letter-spacing: -0.01em; }
header .brand svg { width: 22px; height: 14px; }
header .on { color: var(--ink); font-weight: 600; }
header .install { padding: 3px 10px; border: 1px solid var(--line); border-radius: 7px; background: #fff; color: var(--ink); }
header .install::before { content: "$ "; color: var(--soft); }
nav { padding: 18px 8px 0 10px; border-right: 1px solid var(--line); }
nav h2 { margin: 0 0 4px 10px; color: var(--soft); font-size: 10.5px; font-weight: 600; letter-spacing: 0.07em; text-transform: uppercase; }
nav a { display: block; margin-bottom: 1px; padding: 3px 10px; border-radius: 6px; color: var(--soft); }
nav a.on { background: #e3efe9; color: var(--teal); font-weight: 600; }
nav h2:not(:first-child) { margin-top: 18px; }
nav code { font-size: 11.5px; }
main { padding: 18px 20px 0; }
main .crumb { color: var(--teal); font-size: 11px; font-weight: 600; letter-spacing: 0.07em; text-transform: uppercase; }
h1 { margin: 2px 0 8px; font-size: 25px; line-height: 1.2; font-weight: 700; letter-spacing: -0.02em; }
p { margin: 0; }
p code { padding: 1px 4px; border-radius: 4px; background: var(--wash); }
figure { float: right; width: 100px; margin: 2px 0 0 16px; }
figure svg { display: block; width: 100px; border-radius: 6px; }
figcaption { display: flex; justify-content: space-between; margin-top: 5px; color: var(--soft); font-size: 10.5px; line-height: 1.35; }
figcaption i { display: inline-block; width: 9px; height: 3px; margin: 0 4px 2px 0; border-radius: 2px; vertical-align: middle; }
pre { clear: both; margin: 14px 0 0; padding: 11px 12px; border-radius: 8px; background: var(--wash); }
.c { color: #84958f; font-style: italic; }
.s, .n { color: #bd5417; }
.k { color: var(--teal); font-weight: 600; }
.m, .f { color: #7a4a9e; }
.t { color: #1d6a96; }
table { width: 100%; margin-top: 14px; border-collapse: collapse; }
th { padding: 0 0 5px; border-bottom: 1px solid var(--line); color: var(--soft); font-size: 10.5px; font-weight: 600; letter-spacing: 0.07em; text-align: left; text-transform: uppercase; }
td { padding: 5px 0; border-bottom: 1px solid var(--line); }
td > span { margin-left: 10px; color: var(--soft); font-size: 12px; }
</style>
</head>
<body>
<header>
<a class="brand" href="/"><svg viewBox="0 0 22 14" fill="none" stroke="#147567" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M1.5 9.5Q6 1 11 8.5Q16 1 20.5 9.5"/></svg>sterna</a>
<code class="install">cargo add sterna</code>
<a class="on" href="/guide">Guide</a><a href="/reference">Reference</a><a href="/source">Source</a>
</header>
<nav>
<h2>Guide</h2>
<a href="/guide/install">Install</a><a href="/guide/reading-a-tag">Reading a tag</a><a href="/guide/legs">Legs</a><a class="on" href="/guide/crossings">Crossings</a>
<h2>Reference</h2>
<a href="/reference/track"><code>track</code></a><a href="/reference/legs"><code>legs</code></a><a href="/reference/crossing"><code>crossing</code></a>
</nav>
<main>
<figure>@map@<figcaption><span><i style="background:#ff9451"></i>south</span><span><i style="background:#4ad4c1"></i>north</span></figcaption></figure>
<div class="crumb">Guide</div>
<h1>Crossings</h1>
<p><code>equator</code> gives the day a track first crosses the equator. It finds the first two neighbouring fixes on opposite sides of the line and interpolates between them, so the answer falls between two logged days. A track that stays in one hemisphere gives <code>None</code>.</p>
<pre><span class="k">use</span> sterna::{crossing, track};

<span class="k">let</span> csv = std::fs::<span class="f">read_to_string</span>(<span class="s">"data/tracks.csv"</span>)?;
<span class="k">let</span> year = track::<span class="f">read</span>(&amp;csv);

<span class="c">// Tag 4172: north on day @before@, south on day @after@.</span>
<span class="m">assert_eq!</span>(crossing::<span class="f">equator</span>(&amp;year), <span class="t">Some</span>(<span class="n">@day@</span>));</pre>
<table>
<tr><th>Function</th><th>Returns</th></tr>
<tr><td><code>track::read</code></td><td><code><span class="t">Vec</span>&lt;<span class="t">Fix</span>&gt;</code><span>every row that parses</span></td></tr>
<tr><td><code>legs::split</code></td><td><code>(&amp;[<span class="t">Fix</span>], &amp;[<span class="t">Fix</span>])</code><span>south, then north</span></td></tr>
<tr><td><code>crossing::equator</code></td><td><code><span class="t">Option</span>&lt;<span class="t">f32</span>&gt;</code><span>the day of the first crossing</span></td></tr>
</table>
</main>
</body>
</html>
]=] }
