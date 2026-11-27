# 10 — GPUI UI: message accessories + element construction (build 0.1.0.2208)

Desktop Phoenix's UI is **GPUI** — a native Rust, immediate-mode framework, not
React/Electron. There is no DOM to patch. A UI plugin must (a) construct real
`gpui::Div` / `AnyElement` values by calling Discord's own element builders into
scratch buffers, and (b) splice them into the element tree a render function
hands back. This map covers the **first, highest-value insertion point**:
*message accessories* — content rendered below a message row.

Image base `0x140000000`. All runtime location is by RVA (base-relative); the
VAs below assume that base. Verified by reproducing the locator over
`app/Discord.exe` on disk (PE parse + `.text` scan + `.pdata` walk), not by
trusting the sunbird reference's addresses.

---

## Part 1 — `MessageRow::render` (the hook target)

This function builds one message row's `AnyElement` and is called **once per
visible row per frame** (immediate mode). Hooking it lets us append accessories
under the message.

### It is found structurally, not by a byte pattern

The Win64 prologue of `MessageRow::render` is the generic "8 callee-saved pushes
+ `mov eax, frame_size`", which it **shares** with `build_message_body`,
`MessageContextMenu` and other large functions — so a byte signature is not
unique. Instead it is anchored on a string and the call graph:

1. Find the Rust format template `\x10message-content-\xc0\x00` in `.rdata`
   (`\x10` = len of `message-content-`; `\xc0\x00` = the trailing format spec).
   **This build has two copies.**
2. Find every `lea reg, [rip+disp]` in `.text` that loads a copy; each sits in
   one message-content helper.
3. The single function that calls **every** such helper is `MessageRow::render`
   (intersect the helpers' caller sets).
4. Validate the candidate's prologue; fail closed if it changed.

### Verified addresses

| Symbol | RVA | VA | Notes |
|--------|-----|----|-------|
| `message-content-` template #0 | `+0x14937164` | `0x154937164` | `.rdata` |
| `message-content-` template #1 | `+0x149a092a` | `0x1549a092a` | `.rdata` (2nd copy) |
| `lea` → template #0 | `+0x04672057` | `0x144672057` | inside helper A |
| `lea` → template #1 | `+0x04be62b7` | `0x144be62b7` | inside helper B |
| content helper A | `+0x046705fd` | `0x1446705fd` | callers: `{+0x467058f, +0x101829e9}` |
| content helper B | `+0x04be619b` | `0x144be619b` | callers: `{+0x101829e9}` |
| **`MessageRow::render`** | **`+0x101829e9`** | **`0x1501829e9`** | caller-set intersection = unique |

Intersection: `{+0x467058f, +0x101829e9} ∩ {+0x101829e9} = {+0x101829e9}`.

> Note: the sunbird reference expects *exactly one* template copy (`one(...)`).
> Our build has two, so the reference's own locator would error here. Ember's
> port unions the leas across **all** copies, then intersects — which yields the
> unique result above. (Verified fix; ember's first draft used only the first
> copy and would have found two ambiguous callers.)

### Prologue (validation signature, ember-sig format)

Observed at `+0x101829e9`:
`55 41 57 41 56 41 55 41 54 56 57 53 B8 E8 72 00 00` — i.e. `push rbp; push r15;
push r14; push r13; push r12; push rsi; push rdi; push rbx; mov eax, 0x72e8`
(then `call __chkstk`).

```
55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? ?? ??
```

17 bytes, 4 wildcard (the `__chkstk` frame size). Used only to *confirm* the
structurally-located function, never to find it. The first 12 bytes (8 pushes)
= 12 bytes, so ≥17 bytes must be relocated for the 14-byte inline jump; the
`mov eax, imm32` is relocatable (no RIP operand) — `ember-plugin`'s
`safe_prologue_len` was extended with a `B8..BF` arm for exactly this.

### `message_id` offset chain

Calling convention (Rust sret ABI, Win64):

```
fn MessageRow::render(
    sret: *mut AnyElement,  // rcx — hidden return slot (32 bytes)
    row:  *const MessageRow,// rdx — the row being rendered
    a2, a3, ... +7 stack qwords
) -> *mut AnyElement        // returns sret
```

In a content helper, the id loaded right before the template is
`lea rax, [rcx + 0x7d8]` → **`message_id` sits at `row + 0x7d8`** (a `u64`
snowflake). Decoded by scanning the ≤0x60 bytes before each template `lea` for
`48 8D 81 ?? ?? ?? ??` with a displacement in `0x100..=0x2000`.

The detour reads only this `u64`. It never reads message text, author, tokens or
any other field.

---

## Part 2 — GPUI element-construction primitives (text lines)

To render a vertical stack of styled text lines and splice it under the row, the
following native builders are called (Rust `extern "C"` / sret ABI). ABIs and the
build sequence are ported from the reference; see **status** below for what is
and is not resolved against our binary.

### Builders needed for text lines

| Builder | ABI | Role |
|---------|-----|------|
| `Div::new` | `(sret: *mut Div, loc: *const Location) -> *mut Div` | empty div |
| `Div::flex` / `flex_col` | `(sret: *mut Div, self: *mut Div) -> *mut Div` | flex column |
| `Div::style_mut` | `(self: *mut Div) -> *mut StyleRefinement` | mutable style |
| `Div::child(Div)` | `(sret, self, child: *mut Div) -> *mut Div` | append a div child |
| `Div::push_any` | `(children: *mut SmallVec, child: *mut AnyElement)` | push into children vec |
| `str_into_any` | `(sret: *mut AnyElement, s: *mut SharedString) -> *mut AnyElement` | text → element |
| `Div::into_any_element` | `(sret: *mut AnyElement, self: *mut Div) -> *mut AnyElement` | div → element |
| `alloc_or_oom` | `(align: usize, size: usize) -> *mut u8` | Discord's heap, for `Arc<str>` |

### Build sequence (one accessory under a row)

```
orig = *sret                       // the rendered row element
outer = v_stack(2px)               // Div::new → flex → flex_col → style gap
push_any(outer, orig)              // the message, then…
acc = v_stack(2px); style padding  // indent under the text column
for line in lines:
    d = Div::new; style(font, line_height, color)
    any = str_into_any(SharedString::from(line))
    push_any(d, any)
    acc = Div::child(acc, d)
outer = Div::child(outer, acc)
*sret = Div::into_any_element(outer)   // splice the replacement back
```

### Fixed layout constants (reference, build-stable)

- `Div` scratch buffer: `0x100` bytes (`DIV_CAP`).
- `AnyElement`: `0x20` bytes.
- Other Mana structs (Switch/Button/Modal): `0x800` (not needed for text lines).

### `StyleRefinement` field offsets

The text path writes `font_size`, `line_height`, `text_color`, `gap`,
`padding[]`, `border_widths[]`, `border_color`. These offsets are **not fixed
constants** — they move per build and must be decoded from
`<StyleRefinement as Debug>::fmt` (field name → offset from the derived Debug
impl). The anchor string `StyleRefinement` **is present in our build (2 copies)**,
so the decode is portable; it is not yet implemented (see status).

### Status for our binary

| Item | Status |
|------|--------|
| `message-content-` template, leas, helpers, `MessageRow::render` RVA, `msg_id` offset | **Resolved + verified** (table above) |
| GPUI builder RVAs (`Div::new`, `str_into_any`, `push_any`, `into_any`, …) | **Not resolved.** Needs the reference's `desktop::gpui()` positional callee-walk off the `ActionRow` settings anchor (`ActionRow` present ×4). |
| `StyleRefinement` offsets, `Div.children` offset, struct sizes | **Not resolved.** Needs the Debug-impl offset decoder (`StyleRefinement` present ×2). |

Both decoders rest on a large image/x86 instruction-decoding substrate
(~2,600 lines in the reference) and cannot be verified without disassembly plus
a live client. Until they are ported and verified, `ember-plugin`'s
`gpui::locate()` returns `false`, `supports_accessories()` is `false`, and the
accessory hook is **not installed** (see Part 3 of `docs/port/10_ui_accessories.md`).

---

## Part 3 — Repaint / invalidate path

GPUI is **immediate-mode**: `MessageRow::render` re-runs every frame for each
visible row, so a *synchronous* accessory (built from data in hand during the
detour) appears in that same frame — **no explicit repaint is needed**. This is
why ember v1 needs no repaint plumbing for synchronous providers.

An *asynchronous* accessory (content that arrives after first render, e.g. a
network fetch) would need to invalidate the window to repaint. The reference does
this via its modal redraw path (a GPUI `Window::refresh` / app-context notify
reached through a resolved window handle). That path is **not** built in ember
v1; async-updating accessories are future work.

---

## Confidence

- **High** — `MessageRow::render` location (`+0x101829e9`), the two template
  copies, the lea→helper→caller-intersection chain, the prologue, and the
  `message_id` offset (`+0x7d8`): all reproduced directly over `app/Discord.exe`.
- **High** — the detour reads only a `u64` id; immediate-mode means synchronous
  accessories need no repaint.
- **Low** — GPUI builder RVAs and `StyleRefinement` offsets: ABI and sequence are
  from the reference (a different build); not resolved/verified for ours. The
  anchors they need are present, so the work is porting the decoders, not a
  missing-anchor blocker.
- **Low** — the accessory element tree actually rendering correctly: unverifiable
  without a live client; needs live iteration once the builders resolve.

## Open questions

- Which of the two `message-content-` copies / helpers is the "pending" vs.
  "sent" path (irrelevant to the hook — both share the common caller).
- The reference also tints the message body via `build_message_body` + a
  `RowColors` struct (`message-edited-` template present ×1); not mapped here —
  out of scope for text-line accessories.
- `Div.children` `SmallVec` offset: decoded in the reference from
  `Div::child(Div)`; not yet reproduced for our build.

## Anti-tamper

- Task 03a found no self-checksum on `.text` but did not rule one out. Inline-
  hooking `MessageRow::render` (a hot, every-frame function) is a larger surface
  than the request/gateway hooks; a frame-integrity or hot-patch check would see
  it. No such check is known on this build.
- **v1 exposure is nil**: because `gpui::locate()` returns `false`, the inline
  hook on `MessageRow::render` is never installed. The locator runs read-only
  (and only when the builders resolve), so v1 writes nothing into `.text`.
