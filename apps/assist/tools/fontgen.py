#!/usr/bin/env python3
"""Generate src/font.rs: antialiased proportional bitmap font for the assist. watch app.

Rasterizes Inter SemiBold (SIL OFL 1.1) with Cyrillic, typographic punctuation,
math symbols, arrows, superscripts/subscripts, fractions, Greek and common symbols
into 2-bit greyscale bitmaps (4 levels: transparent, 1/3, 2/3, full coverage).

Usage: python fontgen.py <font.otf> <ppem> <out.rs> [preview.png [y0 step slots margin title_y mode_y hint_y]]

Example (from the app directory):
  python tools/fontgen.py <path>/Inter-SemiBold.otf 24 src/font.rs
"""
import math
import sys
import zlib
import struct

from fontTools.ttLib import TTFont
from fontTools.pens.basePen import BasePen

CORE = (
    [chr(c) for c in range(0x20, 0x7F)]
    + [chr(c) for c in range(0x410, 0x450)]
    + list("Ёё«»„“”‘’‚‛…—–―•◦‣§¶†‡©®™€₽¥£¢№‰′″‾¦¡¿")
)
EXTRA = (
    list("±×÷≈≠≤≥∞√∑∏∫∂∆∅°µ·℃℉")
    + list("←↑→↓↔↕↖↗↘↙↩↪⇐⇒⇔⇧⬆")
    + list("⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ⁿ₀₁₂₃₄₅₆₇₈₉")
    + list("½⅓¼¾⅚⅛⅜⅝⅞⅟")
    + list("ΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡΣΤΥΦΧΨΩαβγδεζηθικλμνξοπρστυφχψω")
    + list("✓✗★☆●○■□▲△▼▽◆◇♥⚠⌘")
)
WANT = sorted(set(CORE + EXTRA), key=ord)
S = 8  # vertical subrows for coverage
MAX_LEVEL = 3  # 2 bits: 0 (empty), 1, 2, 3


class FlattenPen(BasePen):
    def __init__(self, glyph_set, steps=14):
        super().__init__(glyph_set)
        self.contours = []
        self.cur = None
        self.pos = (0, 0)
        self.steps = steps

    def _moveTo(self, pt):
        self.cur = [pt]
        self.pos = pt

    def _lineTo(self, pt):
        self.cur.append(pt)
        self.pos = pt

    def _curveToOne(self, p1, p2, p3):
        p0 = self.pos
        n = self.steps
        for i in range(1, n + 1):
            t = i / n
            mt = 1 - t
            x = mt**3 * p0[0] + 3 * mt * mt * t * p1[0] + 3 * mt * t * t * p2[0] + t**3 * p3[0]
            y = mt**3 * p0[1] + 3 * mt * mt * t * p1[1] + 3 * mt * t * t * p2[1] + t**3 * p3[1]
            self.cur.append((x, y))
        self.pos = p3

    def _qCurveToOne(self, p1, p2):
        p0 = self.pos
        n = self.steps
        for i in range(1, n + 1):
            t = i / n
            mt = 1 - t
            x = mt * mt * p0[0] + 2 * mt * t * p1[0] + t * t * p2[0]
            y = mt * mt * p0[1] + 2 * mt * t * p1[1] + t * t * p2[1]
            self.cur.append((x, y))
        self.pos = p2

    def _closePath(self):
        if self.cur and len(self.cur) > 2:
            self.contours.append(self.cur)
        self.cur = None

    def _endPath(self):
        self._closePath()


def spans_at(contours, y_units):
    xs = []
    for c in contours:
        n = len(c)
        for i in range(n):
            x1, y1 = c[i]
            x2, y2 = c[(i + 1) % n]
            if y1 == y2:
                continue
            if (y1 <= y_units < y2) or (y2 <= y_units < y1):
                x = x1 + (y_units - y1) * (x2 - x1) / (y2 - y1)
                xs.append((x, 1 if y2 > y1 else -1))
    xs.sort()
    out = []
    wind = 0
    for i, (x, d) in enumerate(xs):
        wind += d
        if wind != 0 and i + 1 < len(xs):
            out.append((x, xs[i + 1][0]))
    return out


def rasterize(contours, adv_px, scale, base, height):
    """Coverage per pixel (vertical supersampling, exact horizontal overlap) -> levels 0..3."""
    acc = [[0.0] * max(adv_px, 1) for _ in range(height)]
    for sy in range(S):
        for r in range(height):
            y_units = (base - (r + (sy + 0.5) / S)) / scale
            for xa, xb in spans_at(contours, y_units):
                a = xa * scale
                b = xb * scale
                if b <= 0:
                    continue
                c0 = max(0, int(math.floor(a)))
                c1 = min(len(acc[r]) - 1, int(math.floor(b)))
                for col in range(c0, c1 + 1):
                    ov = min(b, col + 1.0) - max(a, float(col))
                    if ov > 0:
                        acc[r][col] += ov / S
    levels = [[0] * len(row) for row in acc]
    for r, row in enumerate(acc):
        for c, v in enumerate(row):
            if v > 0.001:
                lv = int(v * MAX_LEVEL + 0.5)
                levels[r][c] = max(1, min(MAX_LEVEL, lv))
    return levels


def pack_row(row):
    out = bytearray((len(row) + 3) // 4)
    for i, lv in enumerate(row):
        out[i >> 2] |= lv << ((i & 3) * 2)
    return bytes(out)


def build(font_path, ppem):
    font = TTFont(font_path)
    upem = font["head"].unitsPerEm
    scale = ppem / upem
    cmap = font.getBestCmap()
    gs = font.getGlyphSet()
    hmtx = font["hmtx"]

    chars = []
    missing = []
    for ch in WANT:
        if ord(ch) in cmap:
            chars.append(ch)
        elif ch in CORE:
            missing.append(ch)
    if missing:
        print("missing core chars:", "".join(missing))
    chars = sorted(set(chars), key=ord)

    glyphs = {}
    max_y = -1e9
    min_y = 1e9
    for ch in chars:
        name = cmap[ord(ch)]
        pen = FlattenPen(gs)
        gs[name].draw(pen)
        for c in pen.contours:
            for _, y in c:
                max_y = max(max_y, y)
                min_y = min(min_y, y)
        glyphs[ch] = (pen.contours, hmtx[name][0])

    base = int(math.ceil(max_y * scale))
    desc_px = int(math.ceil(-min_y * scale)) if min_y < 0 else 0
    height = base + desc_px

    pix = bytearray()
    data = []  # (code, adv_px, xoff, yoff, w, h, off)
    for ch in chars:
        contours, adv = glyphs[ch]
        adv_px = max(1, int(adv * scale + 0.5))
        off = len(pix)
        if ch == " ":
            data.append((ord(ch), adv_px, 0, 0, 0, 0, off))
            continue
        levels = rasterize(contours, adv_px, scale, base, height)
        ys = [r for r in range(height) if any(levels[r])]
        if not ys:
            data.append((ord(ch), adv_px, 0, 0, 0, 0, off))
            continue
        y0, y1 = min(ys), max(ys) + 1
        xs = [c for r in range(y0, y1) for c, v in enumerate(levels[r]) if v]
        x0, x1 = min(xs), max(xs) + 1
        w, h = x1 - x0, y1 - y0
        for r in range(y0, y1):
            pix.extend(pack_row(levels[r][x0:x1]))
        data.append((ord(ch), adv_px, x0, y0, w, h, off))

    if len(pix) > 65535:
        raise SystemExit(f"pixel data too large for u16 offsets: {len(pix)}")
    for code, adv_px, xo, yo, w, h, off in data:
        assert 0 <= xo < 64 and 0 <= yo < 64 and 0 <= w < 64 and 0 <= h < 64, (chr(code), xo, yo, w, h)
    return height, base, data, bytes(pix)


RUST_API = r'''fn glyph(ch: char) -> usize {
    let c = ch as u32;
    let find = |c: u32| CODES.binary_search(&(c.min(0xFFFF) as u16)).ok();
    find(c)
        .or_else(|| match ch {
            '\t' => find(' ' as u32),
            _ => None,
        })
        .unwrap_or_else(|| find('?' as u32).unwrap_or(0))
}

/// Advance of one char in px.
pub fn advance(ch: char) -> i32 {
    match ch {
        '\n' => 0,
        _ => i32::from(ADV[glyph(ch)]),
    }
}

pub fn width(s: &str) -> i32 {
    s.chars().map(advance).sum()
}

const MAX_OPEN: usize = 24;

#[derive(Clone, Copy)]
struct Rect {
    x: u8,
    y: u8,
    w: u8,
    h: u8,
    lv: u8,
}

fn level_at(row: &[u8], c: usize) -> u8 {
    (row[c >> 2] >> ((c & 3) * 2)) & 3
}

/// Draws one glyph with vertical merging of equal horizontal runs.
fn draw_glyph(sf: &mut impl Surface, gx: i32, gy: i32, g: usize, shades: &[u16; 4]) {
    let meta = META[g];
    let xo = (meta & 63) as i32;
    let yo = ((meta >> 6) & 63) as i32;
    let w = ((meta >> 12) & 63) as usize;
    let h = ((meta >> 18) & 63) as usize;
    if w == 0 || h == 0 {
        return;
    }
    let off = OFF[g] as usize;
    let rb = (w + 3) / 4;
    let bx = gx + xo;
    let by = gy + yo;
    let empty = Rect { x: 0, y: 0, w: 0, h: 0, lv: 0 };
    let mut open = [empty; MAX_OPEN];
    let mut n = 0usize;
    for r in 0..h {
        let row = &PIX[off + r * rb..off + (r + 1) * rb];
        let prev_n = n;
        let mut matched: u32 = 0;
        let mut new_n = 0usize;
        let mut c = 0usize;
        while c < w {
            let lv = level_at(row, c);
            if lv == 0 {
                c += 1;
                continue;
            }
            let st = c;
            while c < w && level_at(row, c) == lv {
                c += 1;
            }
            let rw = (c - st) as u8;
            let mut hit = false;
            for i in 0..prev_n {
                if open[i].x == st as u8 && open[i].w == rw && open[i].lv == lv {
                    open[i].h += 1;
                    matched |= 1 << i;
                    hit = true;
                    break;
                }
            }
            if !hit {
                if prev_n + new_n < MAX_OPEN {
                    open[prev_n + new_n] = Rect { x: st as u8, y: r as u8, w: rw, h: 1, lv };
                    new_n += 1;
                } else {
                    sf.rect(bx + st as i32, by + r as i32, i32::from(rw), 1, shades[lv as usize]);
                }
            }
        }
        for i in 0..prev_n {
            if matched & (1 << i) == 0 {
                let q = open[i];
                sf.rect(
                    bx + i32::from(q.x),
                    by + i32::from(q.y),
                    i32::from(q.w),
                    i32::from(q.h),
                    shades[q.lv as usize],
                );
            }
        }
        let mut keep = 0usize;
        for i in 0..prev_n {
            if matched & (1 << i) != 0 {
                if keep != i {
                    open[keep] = open[i];
                }
                keep += 1;
            }
        }
        if keep != prev_n {
            for k in 0..new_n {
                open[keep + k] = open[prev_n + k];
            }
        }
        n = keep + new_n;
    }
    for i in 0..n {
        let q = open[i];
        sf.rect(
            bx + i32::from(q.x),
            by + i32::from(q.y),
            i32::from(q.w),
            i32::from(q.h),
            shades[q.lv as usize],
        );
    }
}

/// Draws `s` from `x`; returns the x after it. `shades` is a 4-entry palette (0 unused, 1..3 coverage).
pub fn draw(sf: &mut impl Surface, x: i32, y: i32, s: &str, shades: &[u16; 4]) -> i32 {
    let mut x = x;
    for ch in s.chars() {
        if ch == '\n' {
            continue;
        }
        let g = glyph(ch);
        draw_glyph(sf, x, y, g, shades);
        x += i32::from(ADV[g]);
    }
    x
}

/// `text` centred on `cx`.
pub fn centre(sf: &mut impl Surface, cx: i32, y: i32, text: &str, shades: &[u16; 4]) {
    draw(sf, cx - width(text) / 2, y, text, shades);
}

/// Greedy word wrap into `out`, lines at most `px` wide (`\n` breaks, a longer word is cut hard).
/// Returns the number of lines; the last slot gets all the rest.
pub fn wrap<'a>(text: &'a str, px: i32, out: &mut [&'a str]) -> usize {
    let mut n = 0;
    let mut rest = text.trim_start_matches(' ');
    while !rest.is_empty() && n < out.len() {
        if n + 1 == out.len() {
            out[n] = rest;
            return n + 1;
        }
        let (line, next) = split(rest, px);
        out[n] = line.trim_end_matches(' ');
        n += 1;
        rest = next.trim_start_matches(' ');
    }
    n
}

fn split(s: &str, px: i32) -> (&str, &str) {
    let (mut space, mut w) = (None, 0);
    for (i, ch) in s.char_indices() {
        if ch == '\n' {
            return (&s[..i], &s[i + 1..]);
        }
        w += advance(ch);
        if w > px {
            if ch == ' ' {
                return (&s[..i], &s[i..]);
            }
            return match space {
                Some(j) if j > 0 => (&s[..j], &s[j..]),
                _ => {
                    let k = if i == 0 { ch.len_utf8() } else { i };
                    (&s[..k], &s[k..])
                }
            };
        }
        if ch == ' ' {
            space = Some(i);
        }
    }
    (s, "")
}

/// One wrapped line of `text` starting at byte `from` for width `max_px`:
/// `(start, end, start of the next line)` in bytes. Spaces at the start are skipped,
/// `\n` is a hard break, a word is moved to the next line whole when it fits there.
pub fn line_from(text: &str, from: usize, max_px: i32) -> Option<(usize, usize, usize)> {
    if from >= text.len() || max_px <= 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut start = from;
    while start < bytes.len() && bytes[start] == b' ' {
        start += 1;
    }
    if start >= bytes.len() {
        return None;
    }
    if bytes[start] == b'\n' {
        return Some((start, start, start + 1));
    }
    let (line, next) = split(&text[start..], max_px);
    let end = start + line.trim_end_matches(' ').len();
    let next = if next.is_empty() { text.len() } else { start + (text[start..].len() - next.len()) };
    Some((start, end, next))
}

/// Line number `index` of `text` wrapped to `width_at(line_index)` px: `(start, end)` in bytes.
pub fn line_at(text: &str, width_at: impl Fn(usize) -> i32, index: usize) -> Option<(usize, usize)> {
    let mut from = 0usize;
    let mut i = 0usize;
    loop {
        let (s, e, next) = line_from(text, from, width_at(i))?;
        if i == index {
            return Some((s, e));
        }
        i += 1;
        if next <= from || next >= text.len() {
            return None;
        }
        from = next;
    }
}

/// How many lines `text` takes when wrapped to `width_at(line_index)` px.
pub fn wrap_count(text: &str, width_at: impl Fn(usize) -> i32) -> usize {
    let mut from = 0usize;
    let mut i = 0usize;
    while let Some((_, _, next)) = line_from(text, from, width_at(i)) {
        i += 1;
        if next <= from || next >= text.len() {
            break;
        }
        from = next;
    }
    i
}
'''


def grey565(v):
    v = max(0, min(255, int(v + 0.5)))
    return ((v & 0xF8) << 8) | ((v & 0xFC) << 3) | (v >> 3)


def emit_rust(height, data, pix, font_name):
    codes = ", ".join(str(c) for c, *_ in data)
    advs = ", ".join(str(a) for _, a, *_ in data)
    offs = ", ".join(str(off) for *_, off in data)
    metas = ", ".join(
        str(xo | (yo << 6) | (w << 12) | (h << 18))
        for _, _, xo, yo, w, h, _ in data
    )
    white = [0] + [grey565(255 * lv / MAX_LEVEL) for lv in range(1, MAX_LEVEL + 1)]
    muted = [0] + [grey565(128 * lv / MAX_LEVEL) for lv in range(1, MAX_LEVEL + 1)]
    out = []
    out.append("//! Antialiased proportional text font for the watch app (generated by tools/fontgen.py).")
    out.append(f"//! {font_name}: SIL Open Font License 1.1, Copyright (c) The Inter Project Authors.")
    out.append("//! 4-level (2-bit) coverage bitmaps: ASCII, Cyrillic, typography, math, arrows, Greek, symbols.")
    out.append("//! Do not edit by hand.")
    out.append("")
    out.append("use cmf_wp2_ui::Surface;")
    out.append("")
    out.append("/// Height of the line box in px (glyphs sit at y..y+HEIGHT).")
    out.append(f"pub const HEIGHT: i32 = {height};")
    out.append("")
    out.append("/// 4-level palette for white text (alpha blended over black).")
    out.append(f"pub static WHITE: [u16; 4] = [{', '.join(map(str, white))}];")
    out.append("/// 4-level palette for dimmed text (half brightness).")
    out.append(f"pub static MUTED: [u16; 4] = [{', '.join(map(str, muted))}];")
    out.append("")
    out.append(f"static CODES: [u16; {len(data)}] = [{codes}];")
    out.append(f"static ADV: [u8; {len(data)}] = [{advs}];")
    out.append(f"static OFF: [u16; {len(data)}] = [{offs}];")
    out.append(f"static META: [u32; {len(data)}] = [{metas}];")
    out.append(f"static PIX: [u8; {len(pix)}] = [")
    line = "    "
    for b in pix:
        item = f"{b}, "
        if len(line) + len(item) > 114:
            out.append(line.rstrip())
            line = "    "
        line += item
    if line.strip():
        out.append(line.rstrip())
    out.append("];")
    out.append("")
    out.append(RUST_API)
    return "\n".join(out) + "\n"


def png_gray(path, w, h, pixels):
    raw = b"".join(b"\x00" + bytes(row) for row in pixels)

    def chunk(t, d):
        c = struct.pack(">I", len(d)) + t + d
        return c + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 0, 0, 0, 0)
    open(path, "wb").write(
        b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    )


def preview(path, height, data, y0, step, slots, margin, title_y, mode_y, hint_y):
    by_char = {chr(c): (a, xo, yo, w, h, off) for c, a, xo, yo, w, h, off in data}
    w = h = 466
    img = [[0] * w for _ in range(h)]

    def draw(s, x, y, base=255):
        for ch in s:
            a, xo, yo, gw, gh, off = by_char.get(ch) or by_char["?"]
            rb = (gw + 3) // 4
            for r in range(gh):
                for c in range(gw):
                    lv = (PIX[off + r * rb + (c >> 2)] >> ((c & 3) * 2)) & 3
                    if lv == 0:
                        continue
                    g = int(base * lv / 3 + 0.5)
                    px, py = x + xo + c, y + yo + r
                    if 0 <= px < w and 0 <= py < h and g > img[py][px]:
                        img[py][px] = g
            x += a
        return x

    def width(s):
        return sum((by_char.get(ch) or by_char["?"])[0] for ch in s)

    def centre(y, s, base=255):
        draw(s, 233 - width(s) // 2, y, base)

    def chord(ya, yb, m):
        dy = max(abs(ya - 233), abs(yb - 233))
        hh = math.isqrt(max(233 * 233 - dy * dy, 0)) - m
        return 233 - hh, 233 + hh

    centre(title_y, "assist.")
    centre(mode_y, "облако", 128)
    text = (
        "Корень √196 = 14, угол 45°, 2 × 3 ≤ 10 ≠ 7. Ответ: «Связь с часами» → готова! "
        "α + β ≈ π/2, x² + y² = z²; ½ ≤ ¾, 10⁻³, H₂O, ↑ ↓ ← →, ✓ ✗ ★ ⚠ №5. "
        "Обычный длинный ответ ассистента, чтобы проверить перенос строк по ширине круглого экрана."
    )
    out = []
    rest = text
    while rest.strip() and len(out) < 30:
        y = y0 + len(out) * step
        x0, x1 = chord(y, y + height, margin)
        maxpx = x1 - x0
        words = rest.split(" ")
        line = ""
        rest_words = []
        for wi, wd in enumerate(words):
            cand = wd if not line else line + " " + wd
            if width(cand) <= maxpx:
                line = cand
            else:
                rest_words = words[wi:]
                break
        else:
            rest_words = []
        out.append(line)
        rest = " ".join(rest_words)
    for i, line in enumerate(out[:slots]):
        centre(y0 + i * step, line)
    if len(out) > slots:
        centre(hint_y, "крутите коронку", 128)
    png_gray(path, w, h, img)
    print("preview lines:", len(out), "first:", out[:3])


PIX = b""


def main():
    global PIX
    font_path, ppem, out_rs = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    height, base, data, PIX = build(font_path, ppem)
    rects = 0
    print(
        f"ppem={ppem} height={height} base={base} glyphs={len(data)} "
        f"pix={len(PIX)} bytes, total data={len(PIX) + len(data) * 7}"
    )
    open(out_rs, "w", encoding="utf-8", newline="\n").write(
        emit_rust(height, data, PIX, font_path.replace("\\", "/").split("/")[-1])
    )
    if len(sys.argv) > 4:
        y0 = int(sys.argv[5]) if len(sys.argv) > 5 else 86
        step = int(sys.argv[6]) if len(sys.argv) > 6 else 29
        slots = int(sys.argv[7]) if len(sys.argv) > 7 else 11
        margin = int(sys.argv[8]) if len(sys.argv) > 8 else 12
        title_y = int(sys.argv[9]) if len(sys.argv) > 9 else 26
        mode_y = int(sys.argv[10]) if len(sys.argv) > 10 else 51
        hint_y = int(sys.argv[11]) if len(sys.argv) > 11 else 414
        preview(sys.argv[4], height, data, y0, step, slots, margin, title_y, mode_y, hint_y)


if __name__ == "__main__":
    main()
