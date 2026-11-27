# 10 — Native UI hook: message accessories + view-raw (ember-plugin)

> Plain-English: Ember can now attach native UI *below* a Discord message — a
> "message accessory". A plugin hands back text lines for a given message and the
> accessory pipeline renders them with Discord's own GPUI builders, directly
> under the message. This is Ember's first UI capability. `view-raw` is the proof
> plugin. Privacy: message content only flows into the rendered accessory; it is
> never logged.

## Why this is hard (and what "done" means here)

Discord Phoenix's UI is **GPUI** — native Rust, immediate-mode — not
React/Electron, so there is no markup to patch. Rendering anything means building
real `gpui::Div`/`AnyElement` values by calling Discord's own builders and
splicing them into a render function's output. See `docs/map/10_gpui_ui.md`.

Two things cannot happen in this environment: resolving the GPUI builder
addresses + style-field offsets for our exact build (needs disassembly of a
494 MB stripped image) and confirming the rendered element tree paints without
crashing (needs a live client). So this task delivers the **complete, tested,
fail-safe pipeline**, with the one unverifiable step — the native paint — gated
off so it can never crash Discord, ready to light up once the builders are
resolved live.

## What was built

### GPUI primitives — `crates/ember-plugin/src/gpui.rs`

The text-line subset of the reference's GPUI module: `SharedString`, scratch
buffers (`RawDiv` = `0x100` bytes, `RawAnyElement` = `0x20`), `Style` setters,
and the build sequence (`v_stack` → styled `text_line` → `push_any` →
`into_any`) in `wrap_with_accessories`. `argb_to_hsla` converts plugin colors to
GPUI HSLA. Everything routes through `SYMBOLS`, set only by `locate()`.

**`locate()` returns `false` in v1** (the builder/layout decoder is not ported —
see limits), so `supports_accessories()` is `false` and every builder is a
no-op. Buttons, switches and the settings page are out of scope (view-raw needs
none).

### Accessory hook — `crates/ember-plugin/src/accessories.rs`

- Locates `MessageRow::render` with the build-independent string-anchor +
  caller-intersection method (verified at RVA `+0x101829e9`, `message_id` at
  `row + 0x7d8` — `docs/map/10_gpui_ui.md`).
- `render_row_detour` calls the original, reads the `u64` message id, evaluates
  registered providers, and calls `gpui::wrap_with_accessories` — all inside
  `catch_unwind` (a panic across the GPUI boundary would abort Discord).
- **`install()` is gated behind `gpui::supports_accessories()`.** In v1 that is
  `false`, so it logs and returns **without hooking the hot render function** —
  zero added risk to Discord.

### Public API — `crates/ember-plugin/src/lib.rs`

```rust
// A plugin registers an accessory provider, mirroring on_request / on_event:
ctx.on_message_accessory(|msg: &MessageInfo| -> Vec<Accessory> { … });

pub struct MessageInfo {
    pub message_id: u64,
    pub raw_json: Option<String>, // None in v1 (no message-JSON source yet)
}
pub struct Accessory {
    pub priority: i32,      // lower sorts nearer the message
    pub text: String,       // may contain '\n'; each line → its own styled row
    pub color: Option<u32>, // 0xAARRGGBB; None = muted default
}
```

Providers run on the GPUI render thread (immediate-mode: once per visible row per
frame), so they must be fast and must not block.

New reusable helpers in `lib.rs`: `find_all_leas_to`, `find_callers`, and a
`B8..BF` (`mov r32, imm32`) arm in `safe_prologue_len` for the row prologue.

### Proof plugin — `crates/ember-plugin/src/plugins/view_raw.rs`

Registered in `builtins()` (one line). For each message it provides an accessory:
with `raw_json` present it reveals the raw `content` and pretty-printed JSON;
without a JSON source (v1) it renders a minimal `view-raw · message {id}` line
that proves per-message placement. The JSON extractor is pure and unit-tested.

## Install flow (inside `ember_plugin::install()`)

```
1. HTTP transport hook        (task 04)
2. Gateway event hook         (task 07, non-fatal)
3. Message-accessory hook     (NEW, non-fatal + gated)
   a. gpui::locate()  → false in v1 → log + return (nothing else runs)
   b. [when builders resolve] locate MessageRow::render via template anchor
   c. [when builders resolve] install inline hook, store trampoline + offset
4. Register built-in plugins  (view-raw added)
```

## How to test live (manual — the native render can't be headless-tested)

Until `gpui::locate()` is implemented, step 3 no-ops; `%TEMP%\ember.log` shows
`ember-ui: GPUI native builders not resolved in v1 … fail-safe no-op`, and no
accessory appears. That is the expected, safe v1 state.

Once the GPUI builder + style decoder is ported (`gpui::locate()` resolving
`SYMBOLS`), verify live:

1. Build release, inject, launch Discord, open any channel with messages.
2. Expect a muted `view-raw · message <id>` line under each message. Check
   `%TEMP%\ember.log` for `ember-ui: message accessories hooked
   MessageRow::render at RVA +0x101829e9`.
3. Scroll: accessories track their rows (immediate-mode, no manual refresh).
4. When a `raw_json` source is wired, confirm the accessory shows the raw
   `content` and the pretty JSON under the message.

## Tests (`cargo test --workspace`)

Pure logic only (native render needs a live client):

- `gpui`: `argb_to_hsla` known colors, `Scratch::put`/`Style` bounds, `SharedString`,
  `locate` disabled, `wrap_with_accessories` no-ops without symbols.
- `accessories`: `decode_msg_id_offset` picks the nearest valid displacement;
  providers empty without registration.
- `view_raw`: extracts `content` + pretty JSON (order preserved), empty/missing
  content, invalid JSON, id-proof fallback.
- `lib`: `find_all_leas_to`, `find_callers` (through a synthetic PE + `.pdata`),
  row prologue (`8 pushes + mov eax,imm32`).

All green: ember-plugin 113 passed; workspace clean.

## Privacy

Message content flows only into the returned `Accessory.text` (which the GPUI
layer renders). It is never logged. The hook logs only install success/skip and,
in the detour, nothing with content. The `message_id` read is a bare `u64`.

## Build

```
cargo build --release -p ember-core -p ember-inject -p ember-plugin
cargo test --workspace
```

## Honest limits

- **Native paint is not lit up in v1.** `gpui::locate()` returns `false`: the
  GPUI builder addresses (`Div::new`, `str_into_any`, `push_any`, `into_any`,
  `alloc_or_oom`) and the `StyleRefinement` field offsets are not resolved for
  our build. Doing so requires porting the reference's `desktop::gpui()`
  positional callee-walk and the `<StyleRefinement as Debug>::fmt` offset decoder
  (~2,600 lines of image/x86 substrate) and verifying them with disassembly + a
  live client. The anchors they need (`ActionRow` ×4, `StyleRefinement` ×2) are
  present in our build, so this is porting work, not a dead end.
- **No message-content source.** `MessageInfo.raw_json` is always `None` in v1;
  reading a message by id from Discord's memory needs the reference's `to_value`
  locator (`message.rs`), not built here. view-raw's content path is tested but
  dormant until that source exists.
- **No async repaint.** Synchronous accessories need none (immediate mode).
  Accessories whose content updates after first render would need a GPUI window
  invalidate — not built.
- **One insertion point only.** This covers *message accessories* (content below
  a message) — the point used by view-raw, message-logger, reviewdb, translate,
  spoiler-mode, etc. It does **not** cover the other GPUI insertion points:
  toolbar/action buttons, context menus, the settings UI, the message composer,
  profile popouts, member list, etc. Most of Vencord's ~131 UI patches target
  insertion points **not** built here; each needs its own render-function hook
  and (often) its own builders beyond the text-line subset.
