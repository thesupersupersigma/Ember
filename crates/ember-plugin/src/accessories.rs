//! Message accessories — native UI rendered *below* a message row.
//!
//! This is Ember's first UI capability. It hooks Discord Phoenix's
//! `MessageRow::render` (GPUI, immediate-mode) and, after the original row is
//! built, appends plugin-provided text lines underneath via [`crate::gpui`].
//!
//! # Locating the row renderer (build-independent)
//!
//! Mirrors the sunbird reference's `desktop::message_row`:
//! 1. Find the unique Rust format template `\x10message-content-\xc0\x00` in
//!    `.rdata` (the id a message-content helper formats).
//! 2. Find every `lea reg, [rip+template]` in `.text`; each sits in a helper.
//! 3. The one function that calls *every* such helper is `MessageRow::render`
//!    (intersect the helpers' caller sets).
//! 4. Decode `message_id`'s offset inside the row from the `lea rax, [rcx+disp]`
//!    right before the template load.
//! Validated by the row prologue, so a changed build fails closed.
//!
//! # v1 status
//!
//! The whole install is gated behind [`crate::gpui::supports_accessories`].
//! Because the GPUI builder/layout decoder is not wired in v1 (see
//! `gpui::locate`), `install` logs and returns **without hooking the hot render
//! function** — zero added risk to Discord. The locator and detour below are the
//! ready scaffold; their pure decode logic is unit-tested.
//!
//! # Privacy
//!
//! Message content never touches a log. Only whether the hook installed and how
//! many accessory lines a row produced (a count) are logged.

use std::ffi::c_void;
use std::sync::OnceLock;

use ember_sig::Pattern;

use crate::gpui::{self, RawAnyElement};
use crate::{
    accessory_providers, find_all_leas_to, find_callers, install_inline_hook, log, memfind,
    pdata_lookup, Accessory, MessageInfo,
};

/// `MessageRow::render`: `(sret, row, a2, a3, +7 stack qwords) -> sret`.
/// Rust-ABI sret return; on Win64 the hidden return pointer is arg0.
type RenderRowFn = unsafe extern "C" fn(
    *mut RawAnyElement,
    *const c_void,
    usize,
    usize,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
) -> *mut RawAnyElement;

static ORIG_RENDER_ROW: OnceLock<RenderRowFn> = OnceLock::new();
static MSG_ID_OFFSET: OnceLock<usize> = OnceLock::new();

/// The Rust `Arguments` template a message-content helper formats. `\x10` is the
/// length of `message-content-`; `\xc0\x00` is the trailing format spec.
const CONTENT_TEMPLATE: &[u8] = b"\x10message-content-\xc0\x00";

/// `MessageRow::render` / `build_message_body` prologue (Win64, build
/// 0.1.0.2208): 8 pushes then `mov eax, imm32` before `call __chkstk`.
const ROW_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? ?? ??";

/// `lea rax, [rcx + disp32]` — the message id the template formats.
const MSG_ID_LEA: &str = "48 8D 81 ?? ?? ?? ??";

/// Locate `MessageRow::render` and install the accessory hook.
///
/// Non-fatal and gated: if the GPUI builders are unavailable (v1), or the row
/// can't be located/validated, logs and returns without touching Discord.
///
/// # Safety
///
/// Reads the main module's mapped image; called once from the worker thread
/// before the UI thread renders.
pub unsafe fn install(
    base: *const u8,
    text: (usize, usize),
    rdata: (usize, usize),
    pdata: (usize, usize),
) {
    if ORIG_RENDER_ROW.get().is_some() {
        return;
    }
    // Gate: never hook the hot render path unless we can actually paint.
    if !gpui::locate() {
        return; // gpui::locate already logged the reason
    }
    match unsafe { install_inner(base, text, rdata, pdata) } {
        Ok(func_rva) => log(&format!(
            "ember-ui: message accessories hooked MessageRow::render at RVA +0x{func_rva:x}"
        )),
        Err(e) => log(&format!("ember-ui: message accessories skipped: {e}")),
    }
}

/// # Safety
/// See [`install`].
unsafe fn install_inner(
    base: *const u8,
    text: (usize, usize),
    rdata: (usize, usize),
    pdata: (usize, usize),
) -> Result<usize, String> {
    // SAFETY: [base, base+image) is the mapped main module.
    let rdata_bytes = unsafe { std::slice::from_raw_parts(base.add(rdata.0), rdata.1) };
    // The template can appear more than once (verified: build 0.1.0.2208 has two
    // copies). Each copy is loaded by one `lea` in one content helper; the one
    // function calling *every* such helper is MessageRow::render, so we union
    // the leas across all copies.
    let mut anchors = Vec::new();
    let mut from = 0;
    while let Some(rel) = memfind(&rdata_bytes[from..], CONTENT_TEMPLATE) {
        let off = from + rel;
        anchors.push(base as usize + rdata.0 + off);
        from = off + 1;
    }
    if anchors.is_empty() {
        return Err("message-content template not in .rdata".into());
    }

    let text_bytes = unsafe { std::slice::from_raw_parts(base.add(text.0), text.1) };
    let text_va = base as usize + text.0;

    let mut leas = Vec::new();
    for anchor_va in &anchors {
        leas.extend(find_all_leas_to(text_bytes, text_va, *anchor_va));
    }
    if leas.is_empty() {
        return Err("nothing loads the message-content template".into());
    }

    let msg_id_offset = decode_msg_id_offset(text_bytes, text_va, &leas)
        .ok_or("message id load not found near the template")?;

    // The helpers that reference the template (their function starts via .pdata).
    let mut helpers = Vec::new();
    for &lea_va in &leas {
        let lea_rva = lea_va - base as usize;
        if let Ok((begin, _)) = pdata_lookup(base, pdata, lea_rva) {
            if !helpers.contains(&begin) {
                helpers.push(begin);
            }
        }
    }
    if helpers.is_empty() {
        return Err("no .pdata function contains a template load".into());
    }

    // The single function calling every helper is MessageRow::render.
    let func_rva = unique_common_caller(base, text, pdata, &helpers)
        .ok_or("no single common caller of the content helpers")?;

    // Validate the row prologue; fail closed on a changed build.
    let prologue = Pattern::parse(ROW_PROLOGUE).map_err(|e| format!("bad row prologue: {e}"))?;
    // SAFETY: func_rva is a .text function start within the image.
    let head = unsafe { std::slice::from_raw_parts(base.add(func_rva), 17) };
    if prologue.find(head) != Some(0) {
        return Err(format!(
            "MessageRow::render prologue changed at RVA +0x{func_rva:x}"
        ));
    }

    // Install the inline hook.
    let target = unsafe { base.add(func_rva) as *mut u8 };
    let tramp = unsafe { install_inline_hook(target, render_row_detour as *const ()) }?;
    // SAFETY: trampoline replays the prologue then jumps past it; typed as the
    // original 11-argument sret ABI.
    let orig: RenderRowFn = unsafe { std::mem::transmute(tramp) };
    ORIG_RENDER_ROW
        .set(orig)
        .map_err(|_| "accessory hook already installed (race)".to_string())?;
    let _ = MSG_ID_OFFSET.set(msg_id_offset);
    log(&format!(
        "ember-ui: message id at row +0x{msg_id_offset:x}"
    ));
    Ok(func_rva)
}

/// The function start that calls every helper in `helpers`, or `None` unless
/// exactly one does.
fn unique_common_caller(
    base: *const u8,
    text: (usize, usize),
    pdata: (usize, usize),
    helpers: &[usize],
) -> Option<usize> {
    let text_bytes = unsafe { std::slice::from_raw_parts(base.add(text.0), text.1) };
    let mut common: Option<Vec<usize>> = None;
    for &helper in helpers {
        let callers = find_callers(base, text_bytes, text.0, pdata, helper);
        if callers.is_empty() {
            return None;
        }
        common = Some(match common {
            None => callers,
            Some(prev) => prev.into_iter().filter(|c| callers.contains(c)).collect(),
        });
    }
    match common?.as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// Scan up to 0x60 bytes before each template `lea` for `lea rax, [rcx+disp32]`
/// with a plausible struct offset (0x100..=0x2000); that disp is `message_id`'s
/// byte offset inside the row.
fn decode_msg_id_offset(text: &[u8], text_va: usize, leas: &[usize]) -> Option<usize> {
    let pat = Pattern::parse(MSG_ID_LEA).ok()?;
    for &lea_va in leas {
        let lea_off = lea_va.checked_sub(text_va)?;
        let start = lea_off.saturating_sub(0x60);
        let window = text.get(start..lea_off)?;
        // Prefer the match nearest the template load.
        for at in pat.find_all(window).into_iter().rev() {
            let disp_at = start + at + 3;
            let disp = u32::from_le_bytes(text.get(disp_at..disp_at + 4)?.try_into().ok()?) as usize;
            if (0x100..=0x2000).contains(&disp) {
                return Some(disp);
            }
        }
    }
    None
}

/// Detour: build the original row, then append plugin accessory lines under it.
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn render_row_detour(
    sret: *mut RawAnyElement,
    row: *const c_void,
    a2: usize,
    a3: usize,
    s0: u64,
    s1: u64,
    s2: u64,
    s3: u64,
    s4: u64,
    s5: u64,
    s6: u64,
) -> *mut RawAnyElement {
    let Some(orig) = ORIG_RENDER_ROW.get().copied() else {
        return sret;
    };
    // SAFETY: forwards all arguments verbatim to the original renderer.
    let out = unsafe { orig(sret, row, a2, a3, s0, s1, s2, s3, s4, s5, s6) };

    if row.is_null() || sret.is_null() {
        return out;
    }
    // A panic across the GPUI boundary would abort Discord — contain it.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let &offset = MSG_ID_OFFSET.get().unwrap_or(&0);
        if offset == 0 {
            return;
        }
        // SAFETY: `row` is Discord's live `&MessageRow`; `offset` was decoded
        // from its own message-id load.
        let message_id = unsafe { row.cast::<u8>().add(offset).cast::<u64>().read_unaligned() };
        if message_id == 0 {
            return;
        }
        let lines = run_providers(message_id);
        if !lines.is_empty() {
            // SAFETY: `sret` is the live `AnyElement` this detour returns.
            unsafe { gpui::wrap_with_accessories(sret, &lines) };
        }
    }));
    out
}

/// Evaluate every registered accessory provider for `message_id` and return its
/// lines as `(text, color)` pairs, ordered by ascending priority.
///
/// Providers run on the render thread, so they must be fast and must never
/// block (GPUI is immediate-mode: this runs every frame a row is visible).
fn run_providers(message_id: u64) -> Vec<(String, Option<u32>)> {
    let Ok(providers) = accessory_providers().lock() else {
        return Vec::new();
    };
    if providers.is_empty() {
        return Vec::new();
    }
    let info = MessageInfo {
        message_id,
        raw_json: None,
    };
    let mut items: Vec<Accessory> = Vec::new();
    for provider in providers.iter() {
        items.extend(provider(&info));
    }
    items.sort_by_key(|a| a.priority);
    items
        .into_iter()
        .filter(|a| !a.text.is_empty())
        .map(|a| (a.text, a.color))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_msg_id_offset_picks_nearest_valid_disp() {
        // Build a window: [lea rax,[rcx+0x50]] (too small) ... [lea rax,[rcx+0x2a8]] ... template lea
        // text_va = 0x1000. Place the valid id-lea at offset 0x20, template lea at 0x40.
        let text_va = 0x1000usize;
        let mut text = vec![0x90u8; 0x80];
        // invalid: lea rax,[rcx+0x50]  (disp 0x50 < 0x100) at offset 0x08
        text[0x08..0x0F].copy_from_slice(&[0x48, 0x8D, 0x81, 0x50, 0x00, 0x00, 0x00]);
        // valid: lea rax,[rcx+0x2a8] at offset 0x20
        text[0x20..0x27].copy_from_slice(&[0x48, 0x8D, 0x81, 0xA8, 0x02, 0x00, 0x00]);
        // the template lea sits at VA 0x1040 (offset 0x40)
        let leas = [text_va + 0x40];
        assert_eq!(decode_msg_id_offset(&text, text_va, &leas), Some(0x2A8));
    }

    #[test]
    fn decode_msg_id_offset_none_when_absent() {
        let text = vec![0x90u8; 0x80];
        let leas = [0x1000usize + 0x40];
        assert_eq!(decode_msg_id_offset(&text, 0x1000, &leas), None);
    }

    #[test]
    fn run_providers_empty_without_registration() {
        // No providers registered in a fresh test process → empty.
        assert!(run_providers(123).is_empty());
    }
}
