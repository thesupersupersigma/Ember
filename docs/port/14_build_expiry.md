# 14 — Build-expiry time bomb (ember-core)

> Plain-English: the alpha Phoenix build (0.1.0.2208) is a time bomb. After a
> server-set date it first shows a nag banner ("This build expires in N days.
> Please update to the latest version.") and then, a week later, a hard "Build
> expired" screen that forces an update — which would break every Ember
> signature (they are all pinned to 0.1.0.2208). Ember patches Discord's live
> code so neither the banner nor the hard screen is ever shown. Nothing on disk
> is changed; a restart reverts.

## What changed from the first attempt (important)

The first task-14 fix patched the one function that *computes* the expiry state
(`sub_147FE6560`) to always report "OK". The log confirmed it ran — **but the
banner still showed**. The reason: that state is a **memoized selector**. The
function runs once, its result is **cached** in the model node, and the UI reads
the *cached* value on every render. Ember injects after the cache is already
populated, so forcing the producer changes nothing on screen.

The working fix patches the two places that **read** the cached state at render
time — the banner builder and the "Build expired" screen builder. They run on
every UI build, so they do not care when Ember injects or what was cached.

## The mechanism

Phoenix ships `libdiscord::build_expiry::BuildExpiryClock`, a reactive selector
whose 3-state tag is cached in its model node at `model+0x40`:

- tag **0 = OK** — nothing shown.
- tag **1 = expiring soon** — the nag banner, with a day count.
- tag **2 = expired** — the hard "Build expired" screen.

Two functions read that cached tag at render time — these are the patch sites:

- **Banner shim `sub_147122BD0`** (`+0x7122BD0`): if tag == 1 it builds the
  banner, else it returns "None" (no banner). Its only caller is the screen
  builder below.
- **Screen builder `sub_144A44984`** (`+0x4A44984`, the sole user of the "Build
  expired" string): if tag == 2 it builds the hard screen, else normal content.

The full static map — the selector chain, the comparison constants (a 14-day
grace window and a 7-day banner window), and why the producer patch is inert —
is in `docs/map/14_build_expiry.md`.

## Why there is no date to patch on disk

The decision reads two globals: the expiry base in Unix seconds
(`qword_157E75088`) and an enable flag (`dword_157E75090`). On disk the
timestamp is `0` and the flag is in the "disabled" state; every code reference
to them is a **read** — nothing writes a future date into the image. The expiry
base is populated at **runtime** from Discord's remote-config / experiment
system. So there is **no baked-in constant to edit**: a disk patch would be
overwritten once the server sets the globals. Both the old and new fixes live in
the live code, independent of how or when those globals are set.

> What date does this build actually expire? Undetermined from the static image
> — it is not baked in. The "N days" the alpha shows is computed at runtime from
> the server-provided expiry base against the fixed 14-day grace window.

## The patch — two one-byte render-gate flips (verified against 0.1.0.2208)

`ember.dll` locates each gate by a masked signature in the live `.text`, verifies
the single byte it will change, then flips it.

**Gate 1 — banner shim `sub_147122BD0`** (make it always return "None"):

    anchor (BANNER_SIG — unique, 1 match at 0x147122BD0):
      56 48 83 EC 20 83 7A 30 01 ?? 14 8B 52 34 48 89 CE
    verify byte +9 == 75 (jnz)   ->   write EB (jmp, same target)

The banner is never built, whatever the cached tag holds.

**Gate 2 — screen builder `sub_144A44984`** (make the "expired" branch
unreachable):

    anchor (SCREEN_SIG — unique, 1 match at 0x144A44BFB; the mov [rbp+5A0h],r12
    frame-store prefix is what makes it unique — the bare cmp/jz matches 3 places):
      4C 89 A5 A0 05 00 00 41 83 7C 24 40 ?? 74
    verify byte +12 == 02 (cmp tag,2)   ->   write 03 (cmp tag,3)

The tag is only ever 0/1/2, so "== 3" never holds; the builder always takes the
"not expired" path and the hard screen is never built.

Both are same-length, in-place writes with no relocation. The producer
`sub_147FE6560` is left alone (its value is cached, so patching it is inert), and
the model getter `sub_1449B61A8` is left alone (it has 3 callers — nulling it to
kill both gates at once would be too broad).

## What ember-core does (`apply_expiry_defeat`)

Same shape and fail-safe style as the gate patch (`apply_unlock`):

1. find `.text` by parsing the in-memory PE headers (scan code only),
2. for each gate, via the `patch_expiry_gate` helper: locate it with its
   signature (ember-sig) and require **exactly one** match, verify the byte we
   will change still holds its expected value, then `VirtualProtect` → write the
   one byte → restore protection → `FlushInstructionCache`, and log the site,
3. the two gates are patched **independently** — a miss on one does not block the
   other.

Success logs:

    ember: build-expiry banner suppressed at 0x...
    ember: build-expiry screen suppressed at 0x...

Fail-safe: a missing signature, multiple matches, or a byte mismatch is logged
and skipped (e.g. `ember: build-expiry banner patch skipped: signature not
found …`) — it never crashes Discord. It runs independently of the gate patch
(the success or failure of one does not affect the other). Results go to
`%TEMP%\ember.log`.

## How to test live

1. Fully quit Discord Phoenix, then launch it via Ember (`ember.exe`, which
   injects `ember.dll`).
2. Confirm the client opens with **no** "This build expires in N days…" banner.
3. Confirm **no** "Build expired" screen appears (the hard block).
4. Check `%TEMP%\ember.log` for both:
   - `ember: build-expiry banner suppressed at 0x...`
   - `ember: build-expiry screen suppressed at 0x...`
   A `patch skipped: signature not found` line = the build differs from
   0.1.0.2208; re-derive the signatures (see the map doc's string anchors)
   against the installed binary.

Honest note: the expiry base is server-set, so on a given day the banner may not
appear even without the patch, and the hard screen only triggers at `expiry +
14 days`. The banner is the part normally visible (the alpha has been showing the
"expires in N days" banner); the definitive check is the two log lines confirming
both gates landed, together with the banner's absence on screen. This fix was
verified in IDA against 0.1.0.2208 and compiles/tests clean, but it was **not**
confirmed on a live client in this session — that manual test is still owed.

## Pinned to 0.1.0.2208 (like every other signature)

Both anchors are per-build byte signatures. If Discord ships a new Phoenix build,
these signatures — and all the other Ember signatures — must be re-derived. The
most stable cross-build anchors for re-finding the sites are the banner string
`"This build expires in "`, the type name
`"libdiscord::build_expiry::BuildExpiryClock"`, and the `"Build expired"` string
(addresses in the map doc). The in-place patches touch only the live image; the
on-disk exe is never written, so a restart cleanly reverts and Discord's own
updates are unaffected.
