# 14 — Build-expiry time bomb (Discord.exe, build 0.1.0.2208, x86_64)

## Summary (plain English)

Phoenix has a `libdiscord::build_expiry::BuildExpiryClock` — a reactive
*selector model* that reports one of three states: **OK**, **expiring soon**
(with a day count), or **expired**. Exactly one tiny function computes that
state from `(expiry_timestamp, now)`; everything downstream just reads the
result:

- state **1 ("expiring")** → the nag banner *"This build expires in N day(s).
  Please update to the latest version."*
- state **2 ("expired")** → a hard **"Build expired"** screen.
- state **0 ("OK")** → nothing.

The state is produced by **`sub_147FE6560`** (RVA `+0x7FE6560`), **but that
value is memoized**: the selector computes the enum once and caches the tag in
its model node at `model+0x40`; the UI reads the *cached* tag on every render
and does not re-run the producer. Patching the producer (the original task-14
fix) is therefore **inert** once ember injects after the value is already cached
— which is what happens in practice (the log showed the patch applied, yet the
banner still showed). The working fix patches the two **render gates** that read
the cached tag; they run per render, so they are cache-independent:

- **Gate 1 — banner** shim `sub_147122BD0` (+0x7122BD0): flip its `jnz` to an
  unconditional `jmp` so it always returns "None" → the banner is never built.
- **Gate 2 — hard screen** check in `sub_144A44984` (+0x4A44984): change the
  `cmp tag, 2` immediate to an unreachable value → the "Build expired" screen is
  never built.

Each is a one-byte, same-length, signature-anchored, fail-safe patch (§4/§5).

All findings here are read-only; nothing was written to the binary.

---

## 1. Anchors (confirmed against the image)

| Thing | VA | RVA | Notes |
|---|---|---|---|
| `libdiscord::build_expiry::BuildExpiryClock` type name | `0x153910ABF` | `+0x13910ABF` | packed Rust type-name pool in `.rdata` (not a symbol table) |
| Banner string "This build expires in 1 day. Please update to the latest version." | `0x15635C578` | `+0x1635C578` | `.rdata` |
| "Please update to the latest version." | `0x15338A8DE` | `+0x1338A8DE` | `.rdata` |
| "Build expired" (hard-screen title, via `off_15497A530`) | `0x15497A530` | `+0x15497A530` | `.rdata` pointer; 1 xref |

> **Note on "full Rust symbol names":** the binary ships a packed *type-name
> string pool* used by the selector framework (`discord_desktop_shared::
> selectors::Model<…>`), not a real symbol/export table. `BuildExpiryClock`
> is bytes 0..42 of the pool at `0x153910ABF`. There are **no** named
> functions or globals for `build_expiry` — everything is `sub_*` reached via
> string/xref. `func_query`/`list_globals` by name find nothing.

---

## 2. The chain: selector model → decision → banner / hard block

```
sub_143FF47CF  BuildExpiryClock model get (selector memoize)   RVA +0x3FF47CF
  └ sub_145774C7B → sub_14572B3D2 → sub_14567DA80 → sub_144732236 → sub_1471740D0
       └ sub_147FE6560   DECISION: builds the 3-state enum        RVA +0x7FE6560   (producer; CACHED -> patching it is inert)
       └ sub_147FE6490   sibling bool "still valid?"              RVA +0x7FE6490

sub_144A44984  consumer: banner + "Build expired" screen         RVA +0x4A44984   <-- GATE 2 (hard screen) PATCH SITE
  ├ reads CACHED model tag at [model+0x40]; tag==2 → "Build expired" screen
  └ sub_147122BD0  banner render shim                            RVA +0x7122BD0   <-- GATE 1 (banner) PATCH SITE
       └ sub_147FE6FA0  banner text formatter ("N day(s)")       RVA +0x7FE6FA0
```

### 2a. The decision function — `sub_147FE6560` (+0x7FE6560)

`fn(out: *Enum /*rcx*/, state: *State /*rdx*/, now_ms: u64 /*r8*/) -> *Enum`

Input `state` (built by the callers from the two expiry globals, see §3):

| off | type | meaning |
|---|---|---|
| `+0x00` | u8 | `enabled` = (`dword_157E75090` == 0) |
| `+0x08` | u64 | `expiry_secs` = `qword_157E75088` (Unix seconds — the expiry base) |
| `+0x10` | u8 | app flag (runtime) |
| `+0x11` | u8 | discriminant (`0xFF` default, or a forced state) |

Output `Enum`: `+0x00` u32 `tag` (0 ok / 1 expiring / 2 expired); `+0x04` u32
`days` (tag 1); `+0x08` u64 `ts` (tag 2).

Comparison logic (the active path; disabled/`0xFF`-disc paths fall straight to
`tag = 0`):

```
grace_end = sat(expiry_secs * 1000) + 1_209_600_000        // + 14 days, in ms
if now_ms >= grace_end:                                     // EXPIRED
    tag = 2 ; ts = grace_end
elif (grace_end - now_ms) <= 604_800_000:                  // within last 7 days
    tag = 1 ; days = (grace_end - now_ms) / 86_400_000      // BANNER "N days"
else:
    tag = 0                                                 // OK (> 7 days left)
```

Constants verified in the disassembly: `0x3E8` = 1000 (s→ms), `0x48190800`
= 1_209_600_000 ms = **14-day grace**, `0x240C8400` = 604_800_000 ms = **7-day
banner window**, `0x5265C00` = 86_400_000 ms = 1 day. So a build lives **14
days** past its expiry base, and nags for the **last 7**.

Entry disassembly (a 4-case jump-table switch on the discriminant byte):

```
147fe6560  0F B6 42 11            movzx eax, byte ptr [rdx+11h]   ; discriminant
147fe6564  48 83 F8 03            cmp   rax, 3
147fe6568  77 68                  ja    def_147FE6578             ; -> default (tag 0 paths)
147fe656a  4C 8D 0D 7B 6E 37 0E   lea   r9, jpt_147FE6578
147fe6571  4D 63 14 81            movsxd r10, [r9+rax*4]
147fe6575  4D 01 CA               add   r10, r9
147fe6578  41 FF E2               jmp   r10
...                               ; case bodies write tag at [rcx], days at [rcx+4]
147fe6591  89 01                  mov   [rcx], eax                ; tag
147fe6593  48 89 C8               mov   rax, rcx
147fe6596  C3                     retn                            ; returns out (rcx)
```

No prologue (no push / `sub rsp`), and the normal return is `mov rax,rcx; retn`
— so an early `mov [rcx],0 ; mov rax,rcx ; ret` at the top is stack-balanced
and ABI-correct. **This was the original task-14 patch, and it is inert in
practice**: the selector memoizes the tag (see §2d — the UI reads the *cached*
`model+0x40`, not this function), and ember injects after that cache is already
populated, so forcing the producer changes nothing on screen. The live lever is
the readers (§2c/§2d gates), not this producer.

### 2b. Sibling predicate — `sub_147FE6490` (+0x7FE6490)

`fn(state, now_ms) -> bool` returning `grace_end > now_ms` ("not yet expired").
Used by the model-compute callers to set a cached *"valid-until"* re-render
timestamp (the selector's reactive invalidation clock, app field `+0xC340`).
It does **not** independently gate any user-visible block — the "Build
expired" screen is gated on the **enum tag** from §2a, not on this bool. Left
unpatched (see §4); it is not on the render path, so the two gate patches do
not need it.

### 2c. Banner render — `sub_147122BD0` (+0x7122BD0) → `sub_147FE6FA0` (+0x7FE6FA0) — **GATE 1 (banner) PATCH SITE**

Called from exactly one place (`sub_144A44984`, §2d); its only job is to turn
the cached tag into the banner accessory. Full prologue bytes
(`get_bytes @ 0x147122BD0`): `56 48 83 EC 20 83 7A 30 01 75 14 8B 52 34 48 89 CE E8 …`.

```
sub_147122BD0:
    push rsi ; sub rsp,20h
    cmp dword ptr [rdx+30h], 1     ; cached enum tag (model+0x40) == 1 ("expiring") ?
    jnz short loc_147122BEF        ; (byte +9 = 75) else -> out = -1 (None)   <-- flip 75 -> EB
    mov edx, [rdx+34h]             ; days
    call sub_147FE6FA0             ; format "This build expires in N day(s)..."
```

**Patch:** `75` (jnz) → `EB` (jmp, same rel8 target) at `+0x7122BD9`. The shim
then always returns None, so `sub_144A44984` never builds the banner — whatever
the cached tag holds. (`loc_147122BEF` is the existing None path: `mov qword
ptr [rcx], -1 ; mov rax,rcx ; ret`.)

`sub_147FE6FA0(out, days, …)`: `days == 1` → literal *"This build expires in 1
day. Please update to the latest version."*; else the plural template with the
number formatted in. Pure text; the decision is entirely upstream.

### 2d. Hard block — `sub_144A44984` (+0x4A44984) — **GATE 2 (hard screen) PATCH SITE**

The one consumer that builds both outcomes (confirmed: "Build expired" string
has exactly **one** xref, here):

```c
v11 = sub_1449B61A8(a2, a4);                   // get BuildExpiryClock model node
...
sub_147122BD0(tmp, v11 + 16);                  // GATE 1: render banner if cached tag==1
...
*(QWORD *)v64 = v12;                            // v12 = model
if ( *(DWORD *)(v12 + 64) != 2 )               // GATE 2: cached tag (model+0x40) != EXPIRED
    ... v12 = 0 ... normal (no expired screen) ...
else
    ... build "Build expired" screen ...       // off_15497A530
```

Gate 2 bytes (`get_bytes @ 0x144A44BFB`):
`4C 89 A5 A0 05 00 00` (`mov [rbp+5A0h], r12`) · `41 83 7C 24 40 02`
(`cmp dword ptr [r12+40h], 2`) · `74 1E` (`jz` → build the screen).

**Patch:** the compared immediate `02` → `03` at `+0x4A44C07`. The tag is a
closed enum (0/1/2), so it is never `3`; the `jz` to the screen never fires and
the builder always falls to the "not expired" path (`v12 = 0`). The frame-store
`mov [rbp+5A0h],r12` prefix is what makes the signature unique — the bare
`cmp [r12+40h],2 / jz` occurs 3× in the image.

So: **tag 1 → nag banner (gate 1); tag 2 → "Build expired" hard screen (gate
2); tag 0 → nothing.** Both the banner shim's `[rdx+0x30]` and this
`*(v12+0x40)` read the *same* cached enum tag. `v11 == 0` is handled safely
here (skips to `v12 = 0`), but the model getter `sub_1449B61A8` has 3 callers,
so nulling it is rejected as too broad — the two gate patches are surgical.

**Nag vs. refuse:** it is both — a 7-day countdown banner, then at `expiry +
14 days` a hard "Build expired" screen (state 2 is no longer a banner; the
banner shim renders only state 1). The two gate patches defeat both, per render.

---

## 3. Where the expiry base lives — and why it is *not* an on-disk constant

The two inputs are globals in a writable section (cluster at `0x157E75080`):

| Global | VA | RVA | On-disk value |
|---|---|---|---|
| `qword_157E75088` (expiry seconds) | `0x157E75088` | `+0x17E75088` | **0** |
| `dword_157E75090` (enable flag; nonzero = **disabled**) | `0x157E75090` | `+0x17E75090` | **3** |

All 7 code references to these are **reads** (in `sub_1471740D0`,
`sub_146E37BD0`, `sub_146E37DB0`, `sub_14713B180`, `sub_146DECA60`); no code
writes a future date. On disk the flag is `3` (**expiry disabled**) and the
timestamp is `0`, so **this build ships with no baked-in future expiry date**.
The enable flag + timestamp are populated at **runtime** (Discord's remote
config / experiment system, consistent with the lazy-init guards
`dword_157E750D0/D4` and the `OnceLock`-style accessors). This is the honest,
important finding: there is **no constant to patch** (option B below is not
viable); the robust fix is to neutralize the *decision*, which is independent
of how/when the globals are set.

> **What date does this build expire?** Undetermined from the static image —
> it is not baked in. The "7 days" the alpha shows is computed at runtime from
> a server-provided expiry base against the fixed 14-day grace window.

---

## 4. The patch — two render gates (applied in ember-core; see Part B)

Goal: no banner, no "Build expired" screen, regardless of the cached tag.

The producer-patch approach (force `sub_147FE6560` to tag 0) was tried first and
is **inert**: the tag is memoized at `model+0x40` and read from the cache, and
ember injects after that cache is populated (§2a/§2d). So we patch the two
*readers*, each on the live render path.

### Gate 1 — banner shim `sub_147122BD0` (§2c)

Flip the tag-check branch to always take the "None" path:

```
at +0x7122BD9:   75 (jnz loc_147122BEF)  ->  EB (jmp loc_147122BEF)
```

The shim returns None on every call, so `sub_144A44984` never builds the banner.

### Gate 2 — hard-screen check in `sub_144A44984` (§2d)

Raise the compared tag so the "expired" branch is unreachable:

```
at +0x4A44C07:   cmp dword ptr [r12+40h], 02  ->  cmp ..., 03
```

The enum tag is only ever 0/1/2, so `== 3` never holds; the builder always takes
the "not expired" path and the hard screen is never built.

- **Pros:** each is one in-place byte, same length, no relocation; both run per
  render, so they do not care *when* ember injects or what the selector cached;
  each is anchored by a unique signature (§5) and fails safe (miss → no patch).
- **Cons:** two sites instead of one (the producer's single choke point does not
  work here); pinned to the 0.1.0.2208 instruction shapes (handled by the
  signatures + byte verification).

### Rejected alternatives

- **Patch the producer `sub_147FE6560`** — cached/inert (above); this was the
  original task-14 patch, now replaced.
- **Null the model getter `sub_1449B61A8`** — would kill both gates at once and
  `sub_144A44984` is null-safe, but the getter has **3 callers** (the other two
  unverified for null-safety), so it is too broad. Rejected.
- **Patch the expiry constant / globals** — no on-disk future date exists (§3):
  `qword_157E75088` is `0` on disk and set at runtime, so a disk edit is
  overwritten; the enable flag is a live global, not a static constant. Rejected.

---

## 5. Masked signatures (`ember-sig` `AA BB ?? CC` format)

Two sites; the single masked byte in each is the one we flip, verified before
writing.

### Gate 1 — banner shim (match at the shim start; patch at **match + 9**)

```
56 48 83 EC 20 83 7A 30 01 ?? 14 8B 52 34 48 89 CE
```

- **Masked byte 9** = the `jnz` (`0x75`); we write `0xEB` (jmp, same rel8 target).
- **Anchor:** `cmp [rdx+30h],1` + `mov edx,[rdx+34h]; mov rsi,rcx` — the shim's
  distinctive head; the trailing `call` rel32 is left out of the sig.
- **Uniqueness:** `find_bytes` → **exactly 1 match** at `0x147122BD0` (masked and
  unmasked forms both unique).
- **Verify before writing:** byte at match+9 must be `0x75`.

### Gate 2 — hard-screen check (match at the frame store; patch at **match + 12**)

```
4C 89 A5 A0 05 00 00 41 83 7C 24 40 ?? 74
```

- **Masked byte 12** = the compared immediate (`0x02`); we write `0x03`.
- **Anchor:** the `mov [rbp+5A0h],r12` frame store makes it unique — the bare
  `cmp [r12+40h],2 / jz` (`41 83 7C 24 40 02 74`) matches **3** places.
- **Uniqueness:** `find_bytes` → **exactly 1 match** at `0x144A44BFB`.
- **Verify before writing:** byte at match+12 must be `0x02`.

Most-stable cross-build anchors (confirmation only, not patch sites): the ASCII
banner string *"This build expires in "* at `+0x1635C578`, the type name
*"libdiscord::build_expiry::BuildExpiryClock"* at `+0x13910ABF`, and the
*"Build expired"* pointer `off_15497A530` at `+0x15497A530` (gate 2's function
is its sole xref).

---

## 6. Confidence & open questions

- **High confidence** `sub_147FE6560` is *the* decision: it is the sole
  producer (4 callers, all in the `build_expiry` module at `0x147FE6xxx`) of
  the enum that both the banner shim (`[rdx+0x30]`/`[rdx+0x34]`) and the
  "Build expired" consumer (`*(model+0x40)`) read. The tag→outcome mapping
  (1 = banner, 2 = "Build expired", 0 = nothing) is read directly from the
  disassembly, not assumed.
- **High confidence** the enum value is not transformed between producer and
  consumer: the selector framework wraps the computed value with a 64-byte
  metadata header, placing the enum at `model+0x40`; the tag stays at value
  offset 0 (where `sub_147FE6560` writes it).
- **Cached-selector correction (high confidence, structural):** the UI reads the
  tag from the memoized model node at `model+0x40` (both gates), never by calling
  the producer at render time. That is why the original producer patch applied
  (per the log) yet the banner still showed — ember runs after the cache is
  populated. The fix moved to the two readers, which run every render.
- **Verified in IDA this session:** both gate bytes and both masked signatures
  (each **exactly 1 match**; the gate-2 anchor is needed because the bare
  `cmp/jz` matches 3×); the banner shim's single caller; the single xref of
  "Build expired"; the 14-day grace / 7-day banner constants.
- **Not verified live (honest):** I cannot launch Discord here, so I have not
  seen the banner disappear on a running client. The static chain is complete;
  the live proof is the manual test in Part B.
- **Open / honest:** the actual expiry **date is not in the static image**
  (runtime/server-populated, §3). I did not trace the server message that sets
  `qword_157E75088`/`dword_157E75090` — it is irrelevant to the fix, which
  suppresses the *render* regardless of the cached value.
- **Anti-tamper:** none observed on this path (no self-checksum over
  `.text`; the `v*=-2` seen in callers is ordinary MSVC `/GS`). Same caveat as
  task 03a — a background integrity check elsewhere was not ruled out, so
  ember-core keeps the post-write re-read mitigation.

### Address reference

| Thing | VA | RVA | File off (`.text` −0xA00) | Section |
|---|---|---|---|---|
| **Gate 1 patch byte** (banner shim `jnz`→`jmp`) | `0x147122BD9` | `+0x7122BD9` | `0x71221D9` | `.text` |
| **Gate 2 patch byte** (hard-screen `cmp` imm `02`→`03`) | `0x144A44C07` | `+0x4A44C07` | `0x4A44207` | `.text` |
| Banner shim `sub_147122BD0` (gate 1 fn) | `0x147122BD0` | `+0x7122BD0` | `0x71221D0` | `.text` |
| Consumer / hard screen `sub_144A44984` (gate 2 fn; sole "Build expired" xref) | `0x144A44984` | `+0x4A44984` | `0x4A43F84` | `.text` |
| Producer `sub_147FE6560` (CACHED — not patched) | `0x147FE6560` | `+0x7FE6560` | `0x7FE5B60` | `.text` |
| Sibling bool `sub_147FE6490` | `0x147FE6490` | `+0x7FE6490` | `0x7FE5A90` | `.text` |
| Banner formatter `sub_147FE6FA0` | `0x147FE6FA0` | `+0x7FE6FA0` | `0x7FE65A0` | `.text` |
| Model getter `sub_1449B61A8` (3 callers — not nulled) | `0x1449B61A8` | `+0x49B61A8` | `0x49B57A8` | `.text` |
| Model get `sub_143FF47CF` | `0x143FF47CF` | `+0x3FF47CF` | `0x3FF3DCF` | `.text` |
| Model compute `sub_1471740D0` | `0x1471740D0` | `+0x71740D0` | `0x71736D0` | `.text` |
| Expiry seconds `qword_157E75088` | `0x157E75088` | `+0x17E75088` | — | `.data` |
| Enable flag `dword_157E75090` | `0x157E75090` | `+0x17E75090` | — | `.data` |
| Banner string | `0x15635C578` | `+0x1635C578` | — | `.rdata` |
| "Build expired" ptr `off_15497A530` | `0x15497A530` | `+0x15497A530` | — | `.rdata` |

Image base `0x140000000`. `.text` file delta −0xA00 (from task 01, same
binary). `.data`/`.rdata` offsets omitted — the live patch is in `.text` and
uses the signature, not file offsets.
