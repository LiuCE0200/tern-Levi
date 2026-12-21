# Engine effects — implemented CSS-first capabilities

Use this reference to build Stencil effects. P1–P9 are implemented, not a future engine-work list. Prefer typed CSS extensions and ordinary transitions/keyframes; keep Rust for application state, input, capture/removal boundaries and compositions that actually need a controller. `effects.md` catalogs Apple's effect families and evidence; `framework-catalog.md` is the wider framework evidence inventory. Neither is the implementation contract.

The source of truth is `lib/css/src/native.rs`, the exported `stencil_css` types, `lib/ui/src/paint/native.rs`, and the runnable gallery `lib/window/examples/effects.rs` with `effects/effects.css`. These capabilities approximate effect families; they do **not** establish exact parity with Apple's private glass, text or compositing pipelines.

Contents: 1 Capability map · 2 Copy-ready CSS · 3 Snapshot lifecycle · 4 Runtime contracts and limits · 5 Evidence and recorded compositions

## 1. Capability map

| Family | Implemented authoring surface |
|---|---|
| P1 Smooth unions, buds, merges | `-stencil-shape: shape-union(...)`; rounded rectangles with optional superellipse exponent, shared fill/content clipping/glass geometry (a `glass()` backdrop lenses and lights along the union); no small fixed shape cap; crossings at ≥~20° get a minimum 2px blend (`gfx::ShapeSet::MIN_BLEND`), tangent shapes and facing gaps stay exact. `-stencil-shape-stroke: <length> [inside \| outside]` makes the element the union's outline (`outside`: a contact line beyond the contour) |
| Continuous corners | `corner-shape: round \| squircle \| continuous \| superellipse(K)` (not inherited; theme-geist sets `continuous` on `*, *::before, *::after`). Fills, borders, box-shadows (inset too), outlines, clips, backdrops, images, hit testing, `clip-path: inset(… round …)`; one exponent per box |
| Edge light above content | `-stencil-rim: none \| <image>` + `-stencil-rim-width: hairline \| <length>`; painted above children inside the border edge, follows radius and corner shape. For solid raised surfaces; `glass()` lights its own edge |
| Backdrop sensing | `-stencil-backdrop-sense: none \| auto` → `:-stencil-backdrop-dark`, `:-stencil-backdrop-busy`, inherited `--backdrop-color` |
| Material interpolation | `filter`/`backdrop-filter` lists interpolate pairwise with identity fill-in, house functions included (`color-matrix` → identity, `glass` → formed 0%, `variable-blur` → σ 0, `ripple` → amplitude 0, `snapshot-warp`/`dissolve` → progress 0) |
| Text fitting | `-stencil-ellipsis-at: end \| middle \| path`; `field-sizing: fixed \| content`; `text-decoration-skip-ink: auto \| none`; `text-wrap: balance` (also across broken long tokens) |
| Scroll-driven animation | `scroll-timeline-name`, `scroll-timeline-axis`, `timeline-scope`, `animation-timeline: auto \| none \| <dashed-ident> \| scroll([nearest\|root\|self] \|\| [block\|inline\|x\|y])`, `animation-range: normal \| <lp> [normal \| <lp>]?` |
| Whole-window cross-fade | Rust: `stencil_effects::screen::play_then(&mut ui, ScreenTransition::Fade(ms), \|app\| …)`; old frame gone by 60% (`FADE_GONE`); `ScreenTransition::reduced()` caps at 150ms |
| Facing boxes with concave joins | `-stencil-bridge: bridge(--name side radius reach)` on the host and `-stencil-bridge-name: --name` on each partner |
| P2 Liquid glass | `backdrop-filter: glass([clear \| regular \| frosted \| <0..1>] [<formed %>] [, <tint>])` (a built-in CSS filter function, `FilterFn::Glass` in `lib/css/src/values.rs`, no plugin needed; GPU kernel `lib/gfx/src/glass.rs`): processed-backdrop face (wide blur + one-sided detail, tone/tint per measured iOS curves), inward edge lens over 0.6 × corner radius, a light bead inside the top and bottom edges; follows `color-scheme`, frost doubles from 64 to 160px short side; shaped by `-stencil-shape`. As `filter` it does nothing |
| P3 Living color, mesh, perimeter glow | `background-image: color-field(...)`, `mesh-gradient(...)`, `perimeter-gradient(...)`, `flux(<heat>, <color>, <color>)` (streaming energy that heats to fire; loop `-stencil-time` 0s→60s); field clock via `-stencil-time` |
| P4 Text reveal, replacement, numeric roll | `-stencil-text-effect: reveal | morph | numeric`; retained shaped-cluster effects, no span per character |
| P5 Subtree exit/replacement and mirror | CSS snapshot transition/duration/target plus `stencil_effects::snapshot::UiTransitions::transition_subtree_then`; `snapshot-warp(...)`, `dissolve(...)`, `-stencil-background-extension: mirror` |
| P6 Ripple | `filter` / `backdrop-filter: ripple(...)` with explicit `-stencil-time` |
| P7 Goo, additive light, variable blur | Ordered `color-matrix(...)`, `monochrome(...)`, `variable-blur(...)`; painted `contrast`, `hue-rotate`, `invert`, `sepia`; `mix-blend-mode: plus-lighter` |
| P8 Seeded particles | `-stencil-particles: particles(...)` with explicit clock; `stencil_kit::particles::{ParticleEmitter, poof, sparks, confetti}` for controlled emitters |
| P9 Follow, squash, springs, shape-correct FLIP | `-stencil-follow`, `-stencil-follow-target`, `-stencil-squash`, `spring(duration, bounce)`; kit `motion::{Follow, SquashStretch, flip_morph_spring, SpringAnimation, SpringCallbacks}` |

Ordinary CSS still handles fades, blur-replace, press light, shimmer, spinner rotation and SVG icon motion. Use `flip_spring` / `reveal_spring` for layout choreography, `motion::glide` for panes that retarget mid-flight, `motion::replace` for symbol/label swaps and `motion::clip_frame`/`clip_glide` for labels clipped to a moving fill. Do not replace a cheap static surface with a custom painter just because one is available.

Shipped uses to copy from: the canvas app's prompt (`crates/app/styles/glass.css`: glass + finite field) and Tern (`app/tern`): P1 liquid tab fill (`view/tabbar.rs` `liquid_frames`); P2 `glass()` on every float through `--pop-filter`/`--modal-filter` (`styles/themes.css`), `glass(clear)` on media HUDs and Carly's orb, held slider/switch thumbs and the growing workplane droplet; P3 agent-working edge glow (`styles/stage.css` `.tn-glow`: masked perimeter rings, `steps()`-capped phase) and arrival washes (`update.css`, `kickoff.css`); P4 numeric counts (`view/place.rs` `GitPart`, `.tn-find-n`, `.tn-ib-pip`), status-line morph (`layouts.css` `.sl-run`) and pill reveals; P6 bell and drop ripples (`view/stage.rs` `ripple`, `stage.css` `.rip-bell`/`.rip-drop`).

## 2. Copy-ready CSS

These declarations use the gallery's actual grammar; selectors are illustrative. Lengths accept the engine's length-percentages and `calc()`. CSS times require units (`ms` or `s`); typed `Value::Time` and native descriptor lifetimes use seconds. `-stencil-time` has no implicit running clock: animate it only while the effect is active.

### Shape + glass

For glass placement, token choice, and dynamic behaviors, see `references/glass.md`.

```css
.glass-bud {
  -stencil-shape: shape-union(12px,
    round-rect(18% 6% 64% 24% / 10px),
    round-rect(44% 18% 12% 16% / 10px));
  backdrop-filter: glass(regular, rgb(83 143 235 / 40%));
  transition: -stencil-shape 650ms spring(500ms, .15);
}
.glass-bud.open {
  -stencil-shape: shape-union(12px,
    round-rect(18% 6% 64% 24% / 10px),
    round-rect(12% 48% 76% 44% / 16px));
}
```

`round-rect(x y width height / radius / exponent)` accepts exponent 2–8 (default 2). Smoothness is nonnegative. `-stencil-shape-stroke: none | <length> [inside | outside]` keeps only the band that wide just inside (default) or just outside the union's contour (necks and fillets included, the same width everywhere; `outside` is unclipped by the border box, paints only the background, and wants `pointer-events: none`), so a ring around a liquid body is a second element with the body's `-stencil-shape`, a stroke and the ring's paint as its background; animate both shapes with the same keyframes. `0` shows nothing; `none` ↔ a length is discrete. Glass grammar is `glass([clear | regular | frosted | <number 0..1>] [<formed %>] [, <tint color>])`: frost 0 / ½ / 1 (default `regular`), formed default 100%, the tint's alpha scaling how far the face blends toward it (default the appearance's neutral). The lens band is 0.6 × the largest corner radius (square glass has none); its outer third shows one ring smeared to the rim. Filter lists interpolate pairwise with identity fill-in, so `backdrop-filter: none` or `glass(regular 0%)` → `glass()` materializes glass at opacity 1. Don't add `-stencil-rim`, an inset highlight or a translucent `background` under glass.

### Rim, corners, sensing, scroll timelines

```css
.panel { -stencil-rim: var(--rim); -stencil-rim-width: hairline; }   /* solid raised surfaces only */
.float { backdrop-filter: var(--pop-filter); -stencil-backdrop-sense: auto; }
.float:-stencil-backdrop-busy { box-shadow: var(--pop-shadow-busy); }
.pill:-stencil-backdrop-dark { color-scheme: dark; color: white; }   /* the glass follows color-scheme */
.dot { corner-shape: round; }                 /* only where a circle must stay circular */
.tile { corner-shape: superellipse(2); }      /* n = 2^K; continuous is the house default */
.bar { animation: edge linear both; animation-timeline: --body; animation-range: 0 24px; }
```

`continuous` matches Apple's continuous corner (a superellipse at 1.528665·r, exponent ≈3.26, the 45° point on the circle of radius r); capsules stay capsules; mixed radii share the smallest exponent; bridges, native-view layers and the island morph use the round-equivalent circle. The rim is laid out over the border box, not hit-testable, and paints only gradients/registered image functions. Sensing measures what the backdrop-filter would see (≤32×32 samples), 1–2 frames late, re-measured only when backdrop, box or transform change; deterministic in `shot`; never on WebGPU; the element becomes its own layer and stacking context. Scroll timelines: no `view()`, the `animation` shorthand doesn't reset the timeline longhands, no `animationend`, `motion-at` doesn't seek them.

### Facing boxes

```css
.dock { -stencil-bridge: bridge(--dock top 22px 16px); }
.popup { -stencil-bridge-name: --dock; }
```

Give both boxes the same opaque background. The host fills the join with its background color in its own stacking and clipping context, so place it where the bridge can paint outside its border box. `side` is the edge of the host (`top`, `right`, `bottom`, `left`); `radius` rounds the concave shoulders, `reach` is the maximum gap it can bridge. Both accept CSS lengths or percentages of the host’s size along the join axis. Boxes may be in separate retained fragments, but their viewport transforms must be translations. Layout, hit areas, shadows and backdrop filters are unchanged.

### Color fields, meshes and perimeter light

```css
.living {
  background-image: color-field(
    anchor(#397fff, 20% 40%, 110%, 25% 30%, .8 .6, 0 0),
    anchor(#f34c8c, 50% 55%, 110%, 25% 30%, 1.1 .6, 1 2),
    anchor(#f5b849, 80% 50%, 110%, 25% 30%, 1.4 .6, 2 4));
  animation: color-time 1200ms linear both;
}
@keyframes color-time { from { -stencil-time: 0s; } to { -stencil-time: 3.6s; } }
.mesh {
  background-image: mesh-gradient(
    vertices(vertex(#397fff, 0% 0%), vertex(#f34c8c, 100% 0%), vertex(#f5b849, 100% 100%), vertex(#397fff, 0% 100%)),
    triangles(triangle(0 1 2), triangle(0 2 3)));
}
.rim-field {
  background-image: perimeter-gradient(18px, 0, #397fff 0%, #f34c8c 33%, #f5b849 66%, #397fff 100%);
}
```

Anchor grammar is `anchor(color, x y, positive-radius [, amplitude-x amplitude-y, frequency-x frequency-y, phase-x phase-y])`; frequencies are radians/second and phases radians. Perimeter phase is turns; use the masked-ring recipe to hollow the fill. Mesh triangles use distinct, valid zero-based vertex indices. Gallery colors demonstrate the grammar, not semantic product tokens: choose product tokens for shipped UI.

### Text and numeric changes

```css
.resolve {
  -stencil-text-effect: reveal;
  -stencil-text-offset: 0px -3px;
  -stencil-text-scale: .96 .96;
  -stencil-text-blur: 4px;
  -stencil-text-stagger: .018;
  -stencil-text-duration: 400ms;
  animation: text-reveal 850ms linear both;
}
@keyframes text-reveal { from { -stencil-progress: 0; } to { -stencil-progress: 1; } }
.count {
  font-variant-numeric: tabular-nums;
  -stencil-text-effect: numeric;
  -stencil-text-offset: 0px 18px;
  -stencil-text-blur: 2px;
  -stencil-text-duration: 350ms;
}
```

Reveal uses explicit progress (default 1). `morph` and `numeric` react to ordinary `set_text`; authored/animated `-stencil-progress` overrides their automatic duration clock. Stagger is a nonnegative unitless fraction of the run, compressed for long text so progress 1 finishes every cluster. Ligatures, combining sequences and emoji clusters move together; slot order is shaped paint order, not Unicode scalar order. Use one shaped text node, not per-character DOM. Leave normal labels at `none`; removing the effect class releases old runs, and reduced motion shows committed final text. The public escape hatch is `stencil_effects::glyph` (registered by the `stencil_effects::Effects` plugin) and its `DocumentGlyphEffects` trait on `Document`: `{reveal_glyphs,morph_text,roll_number,clear_glyph_effects}`, also available through `Ui`. Shaped-slot inspection (`glyph_info`, `glyph_ink`, `capture_glyphs`) stays on `stencil_ui::Document` (`stencil_ui::glyphs`).

### Ripple, filters, particles and follow

```css
.ripple.run { filter: ripple(50% 50%, 9px, 24, 5, 200); animation: ripple-time 1400ms linear; }
@keyframes ripple-time { from { -stencil-time: 0s; } to { -stencil-time: 1.4s; } }
.soft-edge { filter: variable-blur(12px, linear-gradient(90deg, transparent, black)); }
.goo { filter: blur(2px) color-matrix(1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 18 -7); }
.ink { filter: monochrome(currentColor 1 1px); } /* Tern only (registered at its boot): a color emoji as line art */
.light { mix-blend-mode: plus-lighter; }
.sparks.run { -stencil-particles: particles(sparks, 42, 32, 700ms, 160); animation: particle-time 1700ms linear both; }
@keyframes particle-time { from { -stencil-time: 0s; } to { -stencil-time: 1.7s; } }
.follow { -stencil-follow: follow(3 .85 -.2); -stencil-follow-target: 0px 0px; -stencil-squash: .15; }
.follow.expanded { -stencil-follow-target: 135px 0px; }
```

Ripple arguments are center, amplitude, frequency, decay, speed (last three nonnegative). Color matrices require exactly 20 whitespace-separated numbers, four rows operating on straight RGBA; filter order is preserved. `monochrome([color] [knockout] [stroke])` (a filter function Tern registers with `stencil_ui::register_filter_fn`, `app/tern/src/view/monochrome.rs`) draws content in one ink (default `currentColor`): each pixel's coverage is its alpha less knockout (0–1, default 1) times its luminance, so dark parts take the full ink, white loses the knockout's share and antialiased edges keep their weight; a nonnegative stroke (default 0) keeps that band inside the silhouette's edge in full ink, so light shapes read as outlines (Tern's text-tab faces: emoji as line art in a state's color, `1 1px`); draw the content itself dark for full ink. Pair it with `Document::glyph_ink` (the box a node's glyphs ink) to size icons from different fonts alike. Particle kinds are `poof|sparks|confetti`, seed/count exact u32, optional positive lifetime (default 1s), optional gravity (default 120 CSS px/s²). Follow takes positive frequency in Hz, nonnegative damping, signed response; squash is bounded to 0–.15. CSS `spring()` requires positive duration and bounce strictly between −1 and 1; it shares `stencil_css::physics::SpringParams` with kit physics.

## 3. Snapshot lifecycle

```css
.outgoing {
  -stencil-snapshot-transition: genie;
  -stencil-snapshot-duration: 700ms;
  -stencil-snapshot-target: 50% 65% 12px 8px;
}
```

CSS describes the exit; it does **not** implicitly capture on DOM removal. The snapshot longhands and the mirror are registered by the `stencil_effects::Effects` plugin. Request it with `UiTransitions::transition_subtree_then(node, callback)`, as in the gallery. Capture occurs on the next paint after restyle/layout. Keep the source mounted until the callback reports `SnapshotStatus::Ready`; only then remove/replace it. Handle failed capture explicitly. Removing first yields `SourceRemoved`; hidden/empty/invalid geometry can also fail. The lower-level APIs are `Document::capture_subtree`, `Ui::capture_subtree_then` and `stencil_ui::snapshot::{Snapshot, SnapshotStatus}` in core, and `stencil_effects::snapshot::{DocumentTransitions::{transition_subtree, play_snapshot, snapshot_playback}, SnapshotTransition, SnapshotPlayback, draw_transition}`.

Capture isolates the real subtree, not the viewport: siblings and ancestor backgrounds are absent; ancestor transforms, clips, opacity and filters remain. Backdrop filters see the isolated capture's content, not an unrelated viewport copy. Inline-only capture selects the source's runs/decorations, not its whole paragraph. CSS snapshot target coordinates are viewport CSS pixels; percentages resolve against the viewport. A retained capture keeps its capture-time size/scale through source removal and viewport/device-scale changes.

Transition values are `none|fade|blur|wipe-left|wipe-right|wipe-up|wipe-down|genie|poof`. For directly filtered content use `snapshot-warp(.5, 10px 20px 40px 50px, .35)` or `dissolve(.5, 42)`. `-stencil-background-extension: mirror` enables mirrored captured content; `stencil_effects::mirror::draw_mirrored` is the explicit API.

A snapshot owns a GPU image lease. Clones share it; drop all owners or call `release()` to release it once recorded scenes are finished. `release()` affects all clones, cancels playback and cancels a pending completion callback; `SnapshotPlayback::cancel()` stops the overlay without reverting DOM changes. Auto playback finishes and stops requesting frames; holding a snapshot handle still retains its image. Reduced motion turns snapshot travel/blur into a fade capped at 150ms.

## 4. Runtime contracts and limits

- **Interpolation:** matching topology interpolates native values and `background-image`; changed list lengths, mesh connectivity, particle kind/count/seed or dissolve seed are discrete. Native filters appearing/disappearing are topology changes, not silently identity-padded. Unregistered custom properties remain discrete; animate the typed property that consumes them.
- **Masks:** variable blur accepts gradients or image URLs, not `none`. URL masks support image `data:` URLs and native local paths / `file://`, **not network fetching**. Missing/undecodable masks have no coverage. `mask-mode: alpha|match-source` reads alpha; `luminance` reads premultiplied sRGB luminance. Node/scene ownership retains GPU resources and drops obsolete masks.
- **Cheap rest:** ordinary text uses its normal path; empty native styles allocate no effect resources. Static fields have no implicit tick. Keep loops finite or explicitly stop them, remove effect classes when no longer needed, and avoid per-frame custom-property changes on ancestors of large subtrees. `stencil_effects::compose::EffectController` (built on the `stencil_effects::gpu` paints and filters) supplies finite `trigger`, `cancel`, `seek`, `is_active` compositions where CSS is insufficient; attaching a painter replaces the node's previous painter.
- **Accessibility:** Increase Contrast routes through `Doc::increase_contrast` to document media settings. Author `(prefers-contrast: more)`; kit supplies stronger text/lines. Test product-specific overrides too. `(prefers-reduced-transparency: reduce)` matches only with the `reduce-transparency` cargo feature, which no app enables. The reduced-motion behaviors above (final text, snapshot fades, `ScreenTransition::reduced()`) are engine capability too: Tern, Reel and stencil-app never pass Reduce Motion to their documents, so write no reduced paths for them (SKILL §6).
- **Caret:** use `-stencil-caret-animation: auto|blink|breathe|steady|caret(on, off, fade)`. Example `caret(680ms, 320ms, 70ms)`; on must be positive, off/fade nonnegative. `auto` uses the document fallback; `blink` is 500/500/0ms, `breathe` 680/320/70ms. These are engine options, not universal Apple behavior.
- **Haptics:** `stencil_window::system::System::haptic(HapticFeedback::{Selection, ImpactLight…ImpactRigid, Success, Warning, Error})` returns a request ID; results arrive as `SystemEvent::Haptic`. iOS uses UIKit's feedback generators and Android `performHapticFeedback` (capability **Available** when the hardware has an actuator); macOS maps them onto AppKit's three trackpad patterns, capability **Unverified**. The outcome is **Submitted** — not proof of physical delivery. Windows, Linux and the web report unsupported; headless replies are simulations. Use tactile requests only for meaningful user actions and always retain visual feedback. Do not claim hardware verification from a request log.

## 5. Evidence and recorded compositions

Keep these sources and estimates separate from the implemented ABI:

- **P1 [community]:** quadratic smooth-min `h = clamp(.5 + .5(b − a)/k, 0, 1); d = mix(b, a, h) − k·h(1 − h)`; for the facing-boundary construction the connection persists while gap `g < k/2`, with bulge `k/4`. Smooth union also swells overlap; tune against a capture. [LiquidGlassKit](https://github.com/DnV1eX/LiquidGlassKit), [IQ smin](https://iquilezles.org/articles/smin).
- **P3 [community]:** [Aurora](https://github.com/tornikegomareli/Aurora/blob/main/Sources/Aurora/AuroraGlow.metal) uses about 11 anchors on Lissajous paths `0.5 + .42·(sin(t·fx + φx), cos(t·fy + φy))`, f .17–.43, reach `.55·max(w,h)`. These are source-example values, not our CSS defaults or Apple internals.
- **P6 [Apple sample]:** WWDC24 ripple sample uses `d = |p − o|`, `t′ = max(0, t − d/speed)`, `r = A·sin(f·t′)·e^(−decay·t′)`, sampled at `p + r·normalize(p − o)`. See [Create custom visual effects](https://developer.apple.com/videos/play/wwdc2024/10151/).
- **P7 [community]:** goo alpha threshold `α′ = 18α − 7` over group blur 0 → 12 → 0 ([CSS-Tricks](https://css-tricks.com/gooey-effect/)); useful for arbitrary images/glyphs that a rounded-rect union cannot describe.
- **P9 [community]:** [Pow](https://github.com/EmergeTools/Pow) follow values f 3, ζ .85, r −.2 are an example, not a platform default. House acceleration squash stays within ±.15.

The macOS 26 recording in touches §1 remains the timing/evidence source, not an implementation parity test. Build its four compositions now with: popup budding = P1 + P2 and independent content blur-replace; content swap = stacked layers or P4 for shaped-cluster motion; submit = FLIP absorption plus P1 neck, mic → dot ring, P1 answer bud, P4 text; living glass = P3 masked by P1 under the rim. Preserve the recording's ordering and estimates without presenting them as universal framework constants.
