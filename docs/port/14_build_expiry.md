# 14 — Build-expiry time bomb (ember-core)

> Plain-English: the alpha Phoenix build (0.1.0.2208) is a time bomb. After a
> server-set date it first shows a nag banner ("This build expires in N days.
> Please update to the latest version.") and then, a week later, a hard "Build
> expired" screen that forces an update — which would break every Ember
> signature (they are all pinned to 0.1.0.2208). Ember now patches one function
> in Discord's live code so the build always reports "not expiring", killing
> both the banner and the hard screen. Nothing on disk is changed; a restart
> reverts.

## The mechanism

Phoenix ships `libdiscord::build_expiry::BuildExpiryClock`, a reactive selector
model with a 3-state enum:

- tag **0 = OK** — nothing is shown.
- tag **1 = expiring soon** — the nag banner, with a day count.
- tag **2 = expired** — the hard "Build expired" screen.

Exactly one function, `sub_147FE6560` (RVA `+0x7FE6560`), computes that enum
from `(expiry_timestamp, now)`. Every downstream consumer — the banner render
shim and the "Build expired" screen builder — reads the *same* enum tag. So
forcing that one function to always produce tag 0 defeats the banner **and** the
hard screen **and** any other consumer of the clock, in a single in-place patch.
The full static map (RVAs, callers, the comparison constants — a 14-day grace
window and a 7-day banner window) is in `docs/map/14_build_expiry.md`.

## Why there is no date to patch on disk

The decision reads two globals: the expiry base in Unix seconds
(`qword_157E75088`) and an enable flag (`dword_157E75090`). On disk the
timestamp is `0` and the flag is in the "disabled" state; every code reference
to them is a **read** — nothing writes a future date into the image. The expiry
base is populated at **runtime** from Discord's remote-config / experiment
system. So there is **no baked-in constant to edit**: a disk patch would be
overwritten once the server sets the globals. The robust fix is to neutralize
the *decision*, which is independent of how or when those globals are set.

> What date does this build actually expire? Undetermined from the static image
> — it is not baked in. The "N days" the alpha shows is computed at runtime from
> the server-provided expiry base against the fixed 14-day grace window.

## The patch (re-verified against 0.1.0.2208 this session)

`ember.dll` locates the decision function by a masked signature in the live
`.text`, verifies the leading opcodes, then overwrites its first 10 bytes:

    anchor (CLOCK_SIG — unique in the image):
      0F B6 42 11 48 83 F8 03 77 ?? 4C 8D 0D ?? ?? ?? ?? 4D 63 14 81 4D 01 CA 41 FF E2
      wildcards: the `ja` rel8 and the `lea r9, jpt` rel32 — both move per build

    verify first 9 bytes (CLOCK_PROLOGUE):  0F B6 42 11 48 83 F8 03 77
      (movzx eax,[rdx+11h] ; cmp rax,3 ; ja ...)

    original first 10 bytes:  0F B6 42 11 48 83 F8 03 77 68
    replacement  (10 bytes):  C7 01 00 00 00 00 48 89 C8 C3
                              (mov dword ptr [rcx],0 ; mov rax,rcx ; ret)

`rcx` is the output enum pointer; writing `0` at offset 0 builds the "OK" variant
(tag 0), and `mov rax,rcx ; ret` returns it — byte-for-byte the function's own
epilogue. The function has no stack prologue, and the overwritten switch is its
only entry, so the stack stays balanced and the rest of the body becomes dead
code. Same length, no relocation.

IDA re-verification (this session, build 0.1.0.2208): the signature matches
**exactly once**, at `0x147FE6560`; the original bytes and the `mov rax,rcx; ret`
epilogue are confirmed in the disassembly; the replacement is valid x64 and
reproduces the clock's own tag-0 (OK) construction. No corrections to the prior
analysis were needed.

## What ember-core does (`apply_expiry_defeat`)

Same shape and fail-safe style as the gate patch (`apply_unlock`):

1. find `.text` by parsing the in-memory PE headers (scan code only),
2. locate the decision fn with `CLOCK_SIG` (ember-sig); require **exactly one** match,
3. verify the first 9 bytes equal `CLOCK_PROLOGUE`,
4. `VirtualProtect` → write the 10 replacement bytes → restore protection →
   `FlushInstructionCache`,
5. log `ember: build expiry defeated at 0x...`.

Fail-safe: a missing signature, multiple matches, or a byte mismatch is logged
and skipped — it never crashes Discord. It runs independently of the gate patch
(the success or failure of one does not affect the other). Results go to
`%TEMP%\ember.log`.

## How to test live

1. Fully quit Discord Phoenix, then launch it via Ember (`ember.exe`, which
   injects `ember.dll`).
2. Confirm the client opens with **no** "This build expires in N days…" banner.
3. Confirm **no** "Build expired" screen appears (the hard block).
4. Check `%TEMP%\ember.log`:
   - `ember: BuildExpiryClock @ RVA +0x7fe6560; forcing state 0 (not expiring)`
     then `ember: build expiry defeated at 0x...` = patched.
   - `ember: build expiry patch skipped: BuildExpiryClock signature not found …`
     = the build differs from 0.1.0.2208; re-derive the signature (see the map
     doc's string anchors) against the installed binary.

Because the expiry base is server-set, the banner may not appear on a given day
even without the patch. The definitive check is the log line confirming the
patch landed, together with the absence of the banner / hard screen once the
server does set an expiry.

## Pinned to 0.1.0.2208 (like every other signature)

The anchor is a per-build byte signature. If Discord ships a new Phoenix build,
this signature — and all the other Ember signatures — must be re-derived. The
most stable cross-build anchors for re-finding the site are the banner string
`"This build expires in "` and the type name
`"libdiscord::build_expiry::BuildExpiryClock"` (addresses in the map doc). The
in-place patch touches only the live image; the on-disk exe is never written, so
a restart cleanly reverts and Discord's own updates are unaffected.
