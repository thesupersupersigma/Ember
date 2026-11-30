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

The state is produced by **`sub_147FE6560`** (RVA `+0x7FE6560`). The clean,
single-site fix is to force that function to always return state **0**. One
10-byte in-place patch kills the banner *and* the "Build expired" screen *and*
any other consumer of the clock, because they all read the same enum.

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
       └ sub_147FE6560   DECISION: builds the 3-state enum        RVA +0x7FE6560   <-- PATCH SITE
       └ sub_147FE6490   sibling bool "still valid?"              RVA +0x7FE6490

sub_144A44984  consumer: banner + "Build expired" screen         RVA +0x4A44984
  ├ reads model tag at [model+0x40]; tag==2 → "Build expired" screen
  └ sub_147122BD0  banner render shim                            RVA +0x7122BD0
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
and ABI-correct.

### 2b. Sibling predicate — `sub_147FE6490` (+0x7FE6490)

`fn(state, now_ms) -> bool` returning `grace_end > now_ms` ("not yet expired").
Used by the model-compute callers to set a cached *"valid-until"* re-render
timestamp (the selector's reactive invalidation clock, app field `+0xC340`).
It does **not** independently gate any user-visible block — the "Build
expired" screen is gated on the **enum tag** from §2a, not on this bool. Left
unpatched (see §4); patching §2a alone is sufficient and complete.

### 2c. Banner render — `sub_147122BD0` (+0x7122BD0) → `sub_147FE6FA0` (+0x7FE6FA0)

```
sub_147122BD0:
    cmp dword ptr [rdx+30h], 1     ; enum tag (model+0x40) == 1 ("expiring") ?
    jnz short <no banner>          ; else -> output -1 (None)
    mov edx, [rdx+34h]             ; days
    call sub_147FE6FA0             ; format "This build expires in N day(s)..."
```

`sub_147FE6FA0(out, days, …)`: `days == 1` → literal *"This build expires in 1
day. Please update to the latest version."*; else the plural template with the
number formatted in. Pure text; the decision is entirely upstream.

### 2d. Hard block — `sub_144A44984` (+0x4A44984)

The one consumer that builds both outcomes (confirmed: "Build expired" string
has exactly **one** xref, here):

```c
v10 = get BuildExpiryClock model(...);       // sub_1449B61A8
...
sub_147122BD0(tmp, v10 + 16);                 // render banner if tag==1
...
if ( *(DWORD *)(v10 + 64) != 2 )              // tag (model+0x40) != EXPIRED
    ... normal (no expired screen) ...
else
    ... build "Build expired" screen ...      // off_15497A530
```

So: **tag 1 → nag banner; tag 2 → "Build expired" hard screen; tag 0 →
nothing.** Both the banner shim's `[rdx+0x30]` and this `*(v10+0x40)` read the
*same* enum bytes produced by `sub_147FE6560`.

**Nag vs. refuse:** it is both — a 7-day countdown banner, then at `expiry +
14 days` a hard "Build expired" screen (state 2 is no longer a banner; the
banner shim renders only state 1). A single patch at §2a defeats both.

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

## 4. Proposed patch (NOT applied here — see Part B)

Goal: the clock never reports "expiring" or "expired" → no banner, no "Build
expired" screen.

### Option A — force the decision to state 0 (RECOMMENDED)

Overwrite the first **10 bytes** of `sub_147FE6560` (RVA `+0x7FE6560`, file
`0x7FE5B60` via the `.text` −0xA00 delta):

```
0F B6 42 11 48 83 F8 03 77 68   ->   C7 01 00 00 00 00 48 89 C8 C3
(movzx eax,[rdx+11h]; cmp rax,3; ja)  (mov dword ptr [rcx],0; mov rax,rcx; ret)
```

Effect: every `BuildExpiryClock` computation returns `tag = 0` immediately;
`out` (rcx) is returned in rax as the ABI requires; the rest of the function
becomes dead code (the switch is the only path in, and we return before it).

- **Pros:** one in-place write, same-length, no relocation; a single choke
  point that covers the banner **and** the "Build expired" screen **and** any
  other consumer of the clock; anchored by a signature (§5) that is **unique**
  in the image and **fails safe** (miss → no patch). Independent of the
  runtime-populated globals, so it holds however the server sets the expiry.
- **Cons:** depends on the switch-prologue shape (handled by the signature +
  byte verification).

### Option B — patch the baked-in expiry constant (NOT viable here)

There is no on-disk future expiry constant to patch (§3): `qword_157E75088`
is `0` on disk and set at runtime. A disk edit would be overwritten. (If one
*wanted* a data-side knob, the equivalent would be forcing the enable flag
`dword_157E75090` to stay nonzero — but that is a live global, not a static
constant, so it is really another code patch, not a cleaner one.) **Rejected
in favour of A.**

**Recommendation: Option A.**

---

## 5. Masked signature (`ember-sig` `AA BB ?? CC` format)

Locates the Option-A patch site; match lands at the function start, patch at
**match + 0x00**:

```
0F B6 42 11 48 83 F8 03 77 ?? 4C 8D 0D ?? ?? ?? ?? 4D 63 14 81 4D 01 CA 41 FF E2
```

- **Wildcards:** byte 9 = `ja` rel8 (distance to default case); bytes 13–16 =
  `lea r9, jpt` rel32 (jump-table address, moves every build). Everything else
  — `movzx eax,[rdx+11h]`, `cmp rax,3`, `movsxd r10,[r9+rax*4]`, `add r10,r9`,
  `jmp r10` — is the stable switch-dispatch shape.
- **Uniqueness:** verified `find_bytes` → **exactly 1 match** at `0x147FE6560`
  in the full image.
- **Verify before writing:** the first 9 bytes must equal
  `0F B6 42 11 48 83 F8 03 77` (the movzx/cmp/ja opcodes). If the signature is
  absent or the bytes differ, skip and log — never patch blindly.

Most-stable cross-build anchor (confirmation only, not the patch site): the
ASCII banner string *"This build expires in "* at `+0x1635C578`, or the type
name *"libdiscord::build_expiry::BuildExpiryClock"* at `+0x13910ABF`.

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
- **Verified, not assumed:** the 14-day grace and 7-day banner window
  constants; the unique signature match; the single xref of "Build expired".
- **Open / honest:** the actual expiry **date is not in the static image**
  (runtime/server-populated, §3). I did not trace the server message that sets
  `qword_157E75088`/`dword_157E75090` — it is irrelevant to the fix, which
  bypasses the decision regardless of their values.
- **Anti-tamper:** none observed on this path (no self-checksum over
  `.text`; the `v*=-2` seen in callers is ordinary MSVC `/GS`). Same caveat as
  task 03a — a background integrity check elsewhere was not ruled out, so
  ember-core keeps the post-write re-read mitigation.

### Address reference

| Thing | VA | RVA | File off (`.text` −0xA00) | Section |
|---|---|---|---|---|
| Decision `sub_147FE6560` (PATCH SITE) | `0x147FE6560` | `+0x7FE6560` | `0x7FE5B60` | `.text` |
| Sibling bool `sub_147FE6490` | `0x147FE6490` | `+0x7FE6490` | `0x7FE5A90` | `.text` |
| Banner shim `sub_147122BD0` | `0x147122BD0` | `+0x7122BD0` | `0x71221D0` | `.text` |
| Banner formatter `sub_147FE6FA0` | `0x147FE6FA0` | `+0x7FE6FA0` | `0x7FE65A0` | `.text` |
| Consumer / hard screen `sub_144A44984` | `0x144A44984` | `+0x4A44984` | `0x4A43F84` | `.text` |
| Model get `sub_143FF47CF` | `0x143FF47CF` | `+0x3FF47CF` | `0x3FF3DCF` | `.text` |
| Model compute `sub_1471740D0` | `0x1471740D0` | `+0x71740D0` | `0x71736D0` | `.text` |
| Expiry seconds `qword_157E75088` | `0x157E75088` | `+0x17E75088` | — | `.data` |
| Enable flag `dword_157E75090` | `0x157E75090` | `+0x17E75090` | — | `.data` |
| Banner string | `0x15635C578` | `+0x1635C578` | — | `.rdata` |
| "Build expired" ptr `off_15497A530` | `0x15497A530` | `+0x15497A530` | — | `.rdata` |

Image base `0x140000000`. `.text` file delta −0xA00 (from task 01, same
binary). `.data`/`.rdata` offsets omitted — the live patch is in `.text` and
uses the signature, not file offsets.
