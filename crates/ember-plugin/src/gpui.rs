//! Minimal native GPUI primitives for message accessories.
//!
//! Discord Phoenix's UI is GPUI (native Rust, immediate-mode), not React. To
//! render anything we must construct real `gpui::Div` / `AnyElement` values in
//! raw scratch buffers by calling Discord's own element builders, then splice
//! them into the tree a render function hands back. This module ports the
//! **text-line subset** of the sunbird reference's `gpui.rs`: enough to build a
//! vertical stack of styled text lines and wrap a rendered row with it. Buttons,
//! switches and the settings page are out of scope (view-raw needs none of them).
//!
//! # Fail-safe contract
//!
//! Every builder goes through [`SYMBOLS`]. [`locate`] is the only thing that
//! sets it. Until it does, every public builder returns `None`/no-op and
//! [`supports_accessories`] is `false`, so the accessory hook never installs and
//! Discord is never touched. A half-resolved layout would write styles to the
//! wrong offsets and crash, so resolution is all-or-nothing.
//!
//! # v1 status (build 0.1.0.2208)
//!
//! [`locate`] is **not wired** in v1: resolving the builders needs the
//! reference's `desktop::gpui()` positional callee-walk plus `gpui_layouts()`
//! struct/style-offset decoder (decoded from `<StyleRefinement as Debug>::fmt`),
//! which rest on a large image/x86 scanning substrate and cannot be verified
//! against our binary with the tooling available here, nor tested without a live
//! client. So `locate` returns `false` and the render path stays dark — safely.
//! The data structures, [`Style`] setters and the build sequence below are the
//! ready scaffold a future, binary-verified `locate` lights up. See
//! `docs/map/10_gpui_ui.md`.

#![allow(dead_code)] // scaffold: symbol-dependent builders are live only once `locate` resolves.

use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};

use crate::log;

// =========================================================================
// Decoded layout (filled by `locate`; sizes are the reference's constants)
// =========================================================================

/// Bytes reserved for a `gpui::Div`, moved by value everywhere.
const DIV_CAP: usize = 0x100;
/// Bytes of a `gpui::AnyElement` (a boxed element + its vtable).
const ANY_ELEMENT: usize = 0x20;

/// Byte offsets of the `StyleRefinement` fields the text-line path writes.
/// Decoded at runtime by `locate`; never a build-constant (offsets move).
#[derive(Clone, Copy, Debug)]
struct StyleOffsets {
    /// Size of the whole `StyleRefinement`; bounds every write.
    bytes: usize,
    font_size: usize,
    line_height: usize,
    /// `Option<Hsla>` text color: a `u32` tag then four `f32`s (20 bytes).
    text_color: usize,
    /// `Option<Hsla>` border color.
    border_color: usize,
    /// `[top, right, bottom, left]` gap/padding/border length fields.
    gap: [usize; 2],
    padding: [usize; 4],
    border_widths: [usize; 4],
}

/// Where a `Div` keeps the fields we reach into directly.
#[derive(Clone, Copy, Debug)]
struct DivLayout {
    /// The `SmallVec<[AnyElement; 2]>` children live, for `push_any`.
    children: usize,
}

// =========================================================================
// Scratch buffers mirroring Discord's move-by-value structs
// =========================================================================

/// A zeroed, 16-aligned buffer at least as large as the Discord struct built in
/// it. Writes past `N` are dropped rather than corrupting the stack.
#[repr(C, align(16))]
pub struct Scratch<const N: usize>([u8; N]);

impl<const N: usize> Scratch<N> {
    pub const fn zeroed() -> Self {
        Self([0; N])
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }

    /// Writes `value` at `at`, or nothing if it would not fit.
    fn put<T>(&mut self, at: usize, value: T) {
        if at + size_of::<T>() <= N {
            // SAFETY: `at + size_of::<T>() <= N`, so the write is in bounds of
            // `self.0`.
            unsafe {
                self.0
                    .as_mut_ptr()
                    .add(at)
                    .cast::<T>()
                    .write_unaligned(value);
            }
        }
    }
}

pub type RawDiv = Scratch<DIV_CAP>;

#[repr(C, align(8))]
pub struct RawAnyElement([u8; ANY_ELEMENT]);

// =========================================================================
// SharedString — GPUI's `Arc<str>`-or-static string
// =========================================================================

/// Mirror of `gpui::SharedString`. `tag == 0x18` is a borrowed `&'static str`;
/// `tag == 0x19` is an `Arc<str>` on Discord's own heap (so Discord's drop glue
/// frees it with the element it is moved into).
#[repr(C)]
pub struct SharedString {
    tag: u8,
    _pad: [u8; 7],
    ptr: *const u8,
    len: usize,
}

impl SharedString {
    pub const fn from_static(s: &'static str) -> Self {
        Self {
            tag: 0x18,
            _pad: [0; 7],
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    /// An `Arc<str>` on Discord's heap when the allocator is resolved; otherwise
    /// an interned, leaked `&'static str` (bounded sets only).
    fn from_str(s: &str) -> Self {
        let Some(sym) = SYMBOLS.get() else {
            return Self::from_static(intern(s));
        };
        // SAFETY: Discord's own `alloc_or_oom(align, size)`; the layout is the
        // one `Arc<str>`'s drop frees: two `usize` counts, then the bytes,
        // padded to 8.
        let inner = unsafe { (sym.alloc_or_oom)(8, (16 + s.len()).next_multiple_of(8)) };
        if inner.is_null() {
            return Self::from_static(intern(s));
        }
        // SAFETY: `inner` holds `16 + s.len()` bytes, aligned to 8.
        unsafe {
            inner.cast::<[usize; 2]>().write([1, 1]);
            std::ptr::copy_nonoverlapping(s.as_ptr(), inner.add(16), s.len());
        }
        Self {
            tag: 0x19,
            _pad: [0; 7],
            ptr: inner.cast_const(),
            len: s.len(),
        }
    }
}

/// Process-lifetime interned strings Discord may borrow as `&'static str`.
static INTERNED: LazyLock<Mutex<HashSet<&'static str>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn intern(s: &str) -> &'static str {
    let mut set = INTERNED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&existing) = set.get(s) {
        return existing;
    }
    let leaked: &'static str = Box::leak(s.to_owned().into_boxed_str());
    set.insert(leaked);
    leaked
}

/// Encodes `Some(AbsoluteLength::Pixels(px))` in GPUI's `StyleRefinement`.
fn gpui_px(px: f32) -> u64 {
    u64::from(px.to_bits()) << 32
}

// =========================================================================
// Resolved builder symbols
// =========================================================================

type DivNewFn = unsafe extern "C" fn(*mut RawDiv, *const c_void) -> *mut RawDiv;
type DivMutFn = unsafe extern "C" fn(*mut RawDiv, *mut RawDiv) -> *mut RawDiv;
type DivStyleMutFn = unsafe extern "C" fn(*mut RawDiv) -> *mut u8;
type DivChildDivFn = unsafe extern "C" fn(*mut RawDiv, *mut RawDiv, *mut RawDiv) -> *mut RawDiv;
type DivIntoAnyFn = unsafe extern "C" fn(*mut RawAnyElement, *mut RawDiv) -> *mut RawAnyElement;
type DivPushAnyFn = unsafe extern "C" fn(*mut c_void, *mut RawAnyElement);
type StrIntoAnyFn = unsafe extern "C" fn(*mut RawAnyElement, *mut SharedString) -> *mut RawAnyElement;
type AllocOrOomFn = unsafe extern "C" fn(usize, usize) -> *mut u8;

/// The native builders [`locate`] resolves. All-or-nothing: the whole struct is
/// set once, or never.
struct GpuiSymbols {
    /// The `&'static Location` static `div_new` takes as its second arg.
    caller_loc: *const c_void,
    div_new: DivNewFn,
    div_flex: DivMutFn,
    div_flex_col: DivMutFn,
    div_style_mut: DivStyleMutFn,
    div_child_div: DivChildDivFn,
    div_into_any: DivIntoAnyFn,
    div_push_any: DivPushAnyFn,
    str_into_any: StrIntoAnyFn,
    alloc_or_oom: AllocOrOomFn,
    style: StyleOffsets,
    div: DivLayout,
}

// SAFETY: only function pointers, a `.rdata` `Location` pointer and POD offsets.
unsafe impl Send for GpuiSymbols {}
unsafe impl Sync for GpuiSymbols {}

static SYMBOLS: OnceLock<GpuiSymbols> = OnceLock::new();

/// Resolve Discord's native GPUI builders + style layout for this image.
///
/// **v1: not wired — always returns `false`** (see module docs). Lighting it up
/// requires porting the reference's `desktop::gpui()` + `gpui_layouts()`
/// decoders and verifying them against our binary. Returning `false` keeps the
/// whole accessory render path a safe no-op.
pub fn locate() -> bool {
    if SYMBOLS.get().is_some() {
        return true;
    }
    log(
        "ember-ui: GPUI native builders not resolved in v1 (layout decoder not ported); \
         message accessories render path disabled — fail-safe no-op",
    );
    false
}

/// Whether the builders needed for text-line accessories are resolved.
#[must_use]
pub fn supports_accessories() -> bool {
    SYMBOLS.get().is_some()
}

// =========================================================================
// Style
// =========================================================================

/// A `Div`'s `StyleRefinement`, written through the decoded field offsets.
struct Style {
    ptr: *mut u8,
    at: &'static StyleOffsets,
}

impl Style {
    fn put<T>(&self, field: usize, value: T) {
        if field + size_of::<T>() <= self.at.bytes {
            // SAFETY: `ptr` is the live `StyleRefinement` of `at.bytes` bytes
            // that `div_style_mut` returned; the write is inside it.
            unsafe { self.ptr.add(field).cast::<T>().write_unaligned(value) };
        }
    }

    /// An 8-byte `Option<Length>` field (see [`gpui_px`]).
    fn length(&self, field: usize, value: u64) {
        self.put(field, value);
    }

    fn lengths(&self, fields: &[usize], value: u64) {
        for &field in fields {
            self.length(field, value);
        }
    }

    /// `Some(Hsla)`: a `u32` tag, then four `f32`s.
    fn hsla(&self, field: usize, hsla: [f32; 4]) {
        if field + 20 <= self.at.bytes {
            self.put(field, 1u32);
            self.put(field + 4, hsla);
        }
    }
}

// =========================================================================
// Builders (live only when SYMBOLS is set)
// =========================================================================

struct Builder {
    sym: &'static GpuiSymbols,
}

impl Builder {
    fn raw_div(&self) -> RawDiv {
        let mut d = RawDiv::zeroed();
        // SAFETY: constructs an empty GPUI `Div` into a buffer that fits it.
        unsafe { (self.sym.div_new)(&raw mut d, self.sym.caller_loc) };
        d
    }

    /// `div.f(..)` for a `Div` builder taking and returning it by value.
    fn chain(&self, f: DivMutFn, mut div: RawDiv) -> RawDiv {
        let mut out = RawDiv::zeroed();
        // SAFETY: `f` moves `div` into `out`; both buffers fit a `Div`.
        unsafe { f(&raw mut out, &raw mut div) };
        out
    }

    fn style_div(&self, div: &mut RawDiv, f: impl FnOnce(&Style)) {
        // SAFETY: `div_style_mut` returns the `Div`'s boxed `StyleRefinement`.
        let ptr = unsafe { (self.sym.div_style_mut)(&raw mut *div) };
        if !ptr.is_null() {
            f(&Style {
                ptr,
                at: &self.sym.style,
            });
        }
    }

    fn v_stack(&self, gap_px: f32) -> RawDiv {
        let d = self.chain(self.sym.div_flex, self.raw_div());
        let mut d = self.chain(self.sym.div_flex_col, d);
        self.style_div(&mut d, |s| s.lengths(&s.at.gap, gpui_px(gap_px)));
        d
    }

    fn push_div(&self, mut parent: RawDiv, mut child: RawDiv) -> RawDiv {
        let mut out = RawDiv::zeroed();
        // SAFETY: moves both `RawDiv`s into `div_child_div`.
        unsafe { (self.sym.div_child_div)(&raw mut out, &raw mut parent, &raw mut child) };
        out
    }

    fn push_any(&self, parent: &mut RawDiv, child: &mut RawAnyElement) {
        // SAFETY: `children` is the `Div`'s `SmallVec<[AnyElement; 2]>`, decoded
        // into `self.sym.div.children` and inside the `Div` buffer.
        unsafe {
            let children = parent.as_mut_ptr().add(self.sym.div.children).cast::<c_void>();
            (self.sym.div_push_any)(children, child);
        }
    }

    /// One styled text line as its own `Div`.
    fn text_line(&self, text: &str, color_hsla: [f32; 4], font_px: f32) -> RawDiv {
        let mut line = self.raw_div();
        self.style_div(&mut line, |s| {
            s.length(s.at.font_size, gpui_px(font_px));
            s.length(s.at.line_height, gpui_px(font_px + 4.0));
            s.hsla(s.at.text_color, color_hsla);
        });
        let mut ss = SharedString::from_str(text);
        // SAFETY: `str_into_any` moves the `SharedString` into a 32-byte
        // `AnyElement`, which we then move into `line`'s children.
        let mut any = unsafe {
            let mut out = MaybeUninit::<RawAnyElement>::uninit();
            (self.sym.str_into_any)(out.as_mut_ptr(), &raw mut ss);
            out.assume_init()
        };
        self.push_any(&mut line, &mut any);
        line
    }

    fn write_any(&self, mut div: RawDiv, sret: *mut RawAnyElement) {
        // SAFETY: writes the 32-byte `AnyElement` directly to the caller's sret.
        unsafe { (self.sym.div_into_any)(sret, &raw mut div) };
    }
}

/// Converts 32-bit ARGB (`0xAARRGGBB`, `0x00RRGGBB` treated as opaque) into
/// GPUI's `[h, s, l, a]` with each component in `0.0..=1.0`.
#[allow(clippy::many_single_char_names)]
pub fn argb_to_hsla(argb: u32) -> [f32; 4] {
    let [alpha, r, g, b] = argb.to_be_bytes().map(|byte| f32::from(byte) / 255.0);
    let a = if alpha == 0.0 && argb != 0 { 1.0 } else { alpha };

    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let l = (max + min) / 2.0;

    let (h, s) = if delta == 0.0 {
        (0.0, 0.0)
    } else {
        let s = delta / (1.0 - (2.0 * l - 1.0).abs());
        let mut h = if (max - r).abs() < f32::EPSILON {
            ((g - b) / delta).rem_euclid(6.0)
        } else if (max - g).abs() < f32::EPSILON {
            (b - r) / delta + 2.0
        } else {
            (r - g) / delta + 4.0
        };
        h /= 6.0;
        if h < 0.0 {
            h += 1.0;
        }
        (h, s)
    };
    [h, s, l, a]
}

/// Default muted color for accessory text with no explicit color.
const MUTED: [f32; 4] = [0.60, 0.08, 0.62, 0.85];

/// Wrap a just-rendered message row `AnyElement` (at `sret`) in a vertical stack
/// with native accessory text lines underneath. Returns `false` (and leaves
/// `sret` untouched) when the builders are not resolved.
///
/// # Safety
///
/// `sret` must point at the live `AnyElement` a `MessageRow::render` detour is
/// about to return. Called only from such a detour.
pub unsafe fn wrap_with_accessories(sret: *mut RawAnyElement, lines: &[(String, Option<u32>)]) -> bool {
    let Some(sym) = SYMBOLS.get() else {
        return false;
    };
    if lines.is_empty() {
        return false;
    }
    let b = Builder { sym };

    // SAFETY (caller contract): take the original rendered element out of
    // `sret`; we write a replacement back in before returning, or restore this
    // one on failure.
    let mut orig = unsafe { std::ptr::read(sret) };

    let mut outer = b.v_stack(2.0);
    b.push_any(&mut outer, &mut orig);

    let mut acc = b.v_stack(2.0);
    // Indent under the message text column (left gutter ~72px).
    b.style_div(&mut acc, |s| {
        s.length(s.at.padding[1], gpui_px(16.0));
        s.length(s.at.padding[2], gpui_px(4.0));
        s.length(s.at.padding[3], gpui_px(72.0));
    });
    for (text, color) in lines {
        let hsla = color.map_or(MUTED, argb_to_hsla);
        for subline in text.lines() {
            if subline.is_empty() {
                continue;
            }
            let line = b.text_line(subline, hsla, 12.0);
            acc = b.push_div(acc, line);
        }
    }
    outer = b.push_div(outer, acc);

    b.write_any(outer, sret);
    true
}

// =========================================================================
// Tests (pure logic only; the native build sequence needs a live client)
// =========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_string_from_static() {
        let s = SharedString::from_static("hello");
        assert_eq!(s.tag, 0x18);
        assert_eq!(s.len, 5);
        assert_eq!(s.ptr, "hello".as_ptr());
    }

    #[test]
    fn scratch_put_in_bounds() {
        let mut s = Scratch::<16>::zeroed();
        s.put(0, 0x1122_3344_5566_7788u64);
        s.put(8, 0xAABB_CCDDu32);
        // SAFETY: reads the 8-byte value just written at offset 0.
        let v = unsafe { s.as_mut_ptr().cast::<u64>().read_unaligned() };
        assert_eq!(v, 0x1122_3344_5566_7788);
    }

    #[test]
    fn scratch_put_out_of_bounds_is_dropped() {
        let mut s = Scratch::<8>::zeroed();
        s.put(4, 0x1122_3344_5566_7788u64); // 4 + 8 > 8 → dropped
        // SAFETY: whole 8-byte buffer stays zero.
        let v = unsafe { s.as_mut_ptr().cast::<u64>().read_unaligned() };
        assert_eq!(v, 0);
    }

    #[test]
    fn style_put_respects_bytes_bound() {
        static OFFSETS: StyleOffsets = StyleOffsets {
            bytes: 16,
            font_size: 0,
            line_height: 8,
            text_color: 0,
            border_color: 0,
            gap: [0, 8],
            padding: [0; 4],
            border_widths: [0; 4],
        };
        let mut buf = [0u8; 16];
        let style = Style {
            ptr: buf.as_mut_ptr(),
            at: &OFFSETS,
        };
        style.length(8, 0xDEAD_BEEF_0000_0000);
        style.length(12, 0x1111_1111_1111_1111); // 12 + 8 > 16 → dropped
        assert_eq!(
            u64::from_le_bytes(buf[8..16].try_into().unwrap()),
            0xDEAD_BEEF_0000_0000
        );
    }

    #[test]
    fn gpui_px_packs_into_high_dword() {
        assert_eq!(gpui_px(0.0), 0);
        assert_eq!(gpui_px(1.0), u64::from(1.0f32.to_bits()) << 32);
    }

    #[test]
    fn argb_to_hsla_known_colors() {
        let close = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3);
        assert!(close(argb_to_hsla(0xFF00_0000), [0.0, 0.0, 0.0, 1.0])); // black
        assert!(close(argb_to_hsla(0xFFFF_FFFF), [0.0, 0.0, 1.0, 1.0])); // white
        assert!(close(argb_to_hsla(0xFFFF_0000), [0.0, 1.0, 0.5, 1.0])); // red
        assert!(close(argb_to_hsla(0xFF00_FF00), [1.0 / 3.0, 1.0, 0.5, 1.0])); // green
        // 0x00RRGGBB with any color bits → opaque.
        assert!((argb_to_hsla(0x00FF_0000)[3] - 1.0).abs() < 1e-3);
        // true zero stays fully transparent.
        assert_eq!(argb_to_hsla(0)[3], 0.0);
    }

    #[test]
    fn locate_is_disabled_in_v1() {
        assert!(!locate());
        assert!(!supports_accessories());
    }

    #[test]
    fn wrap_noop_without_symbols() {
        let mut el = RawAnyElement([0xAB; ANY_ELEMENT]);
        // SAFETY: SYMBOLS is unset in tests, so this returns false without
        // reading/writing `sret`.
        let wrapped = unsafe { wrap_with_accessories(&raw mut el, &[("x".into(), None)]) };
        assert!(!wrapped);
        assert_eq!(el.0, [0xAB; ANY_ELEMENT]); // untouched
    }
}
