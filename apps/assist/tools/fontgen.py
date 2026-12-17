#!/usr/bin/env python3
"""Generate src/font.rs: proportional 1-bit bitmap font for the assist. watch app.

Rasterizes Inter (SIL OFL 1.1) with Cyrillic + typographic punctuation into the same
run-of-rects format cmf_wp2_ui::font uses, but with our own glyph set and size.

Usage: python fontgen.py <font.otf> <ppem> <out.rs> [preview.png]

Example (from the app directory):
  python tools/fontgen.py <path>/Inter-Regular.otf 19 src/font.rs
"""
import math
import sys
import zlib
import struct

from fontTools.ttLib import TTFont
from fontTools.pens.basePen import BasePen

CHARS = (
    [chr(c) for c in range(0x20, 0x7F)]
    + [chr(c) for c in range(0x410, 0x450)]
    + ["Ё", "ё", "«", "»", "…", "—", "–", "“", "”", "‘", "’", "№", "•"]
)
CHARS.sort(key=ord)


class FlattenPen(BasePen):
    def __init__(self, glyph_set, steps=12):
        super().__init__(glyph_set)
        self.contours = []
        self.cur = None
        self.start = (0, 0)
        self.pos = (0, 0)
        self.steps = steps

    def _moveTo(self, pt):
        self.cur = [pt]
        self.start = pt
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
    """Sorted crossings (x, dir) of contours with horizontal scanline y_units (font units)."""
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
    i = 0
    while i < len(xs):
        x, d = xs[i]
        wind += d
        if wind != 0 and i + 1 < len(xs):
            out.append((x, xs[i + 1][0]))
        i += 1
    return out


def rasterize(contours, adv_px, scale, base, height):
    rows = [[False] * max(adv_px, 1) for _ in range(height)]
    for r in range(height):
        y_units = (base - (r + 0.5)) / scale
        for xa, xb in spans_at(contours, y_units):
            for col in range(max(adv_px, 1)):
                xc = (col + 0.5) / scale
                if xa < xc < xb:
                    rows[r][col] = True
    rects = []
    open_by_shape = {}
    for r, row in enumerate(rows):
        c = 0
        row_runs = []
        while c < len(row):
            if not row[c]:
                c += 1
                continue
            start = c
            while c < len(row) and row[c]:
                c += 1
            row_runs.append((start, c - start))
        # vertical merge: extend a rect with the same (x, w) that reached row r-1
        new_open = {}
        for x, w in row_runs:
            prev = open_by_shape.get((x, w))
            if prev is not None:
                rects[prev][3] += 1
                new_open[(x, w)] = prev
            else:
                rects.append([x, r, w, 1])
                new_open[(x, w)] = len(rects) - 1
        open_by_shape = new_open
    return [(x, y, w, h) for x, y, w, h in rects]


def build(font_path, ppem):
    font = TTFont(font_path)
    upem = font["head"].unitsPerEm
    scale = ppem / upem
    cmap = font.getBestCmap()
    gs = font.getGlyphSet()
    hmtx = font["hmtx"]

    glyphs = {}
    max_y = -1e9
    min_y = 1e9
    for ch in CHARS:
        name = cmap.get(ord(ch))
        if name is None:
            raise SystemExit(f"missing glyph for U+{ord(ch):04X} {ch!r}")
        pen = FlattenPen(gs)
        gs[name].draw(pen)
        for c in pen.contours:
            for _, y in c:
                max_y = max(max_y, y)
                min_y = min(min_y, y)
        glyphs[ch] = (pen.contours, hmtx[name][0])

    # highest pixel row any glyph touches -> base (baseline) below line top
    top_px = max_y * scale
    base = int(math.ceil(top_px)) + 1
    desc_px = int(math.ceil(-min_y * scale)) if min_y < 0 else 0
    height = base + desc_px
    if height > 255:
        raise SystemExit("height too big")

    data = []
    for ch in CHARS:
        contours, adv = glyphs[ch]
        adv_px = max(1, int(adv * scale + 0.5)) if ch != " " else int(adv * scale + 0.5)
        if ch == " ":
            rects = []
        else:
            rects = rasterize(contours, adv_px, scale, base, height)
        data.append((ord(ch), adv_px, rects))

    # sanity: rect coordinates fit u8
    for code, adv_px, rects in data:
        for x, y, w, h in rects:
            assert 0 <= x < 256 and 0 <= y < 256 and 0 < w < 256 and 0 < h < 256, (chr(code), x, y, w, h)
    return height, base, data


def emit_rust(height, data, font_name):
    codes = ", ".join(str(c) for c, _, _ in data)
    advs = ", ".join(str(a) for _, a, _ in data)
    offs = []
    all_rects = []
    for _, _, rects in data:
        offs.append(len(all_rects))
        all_rects.extend(rects)
    offs.append(len(all_rects))
    out = []
    out.append("//! Proportional 1-bit text font for the watch app (generated by tools/fontgen.py).")
    out.append(f"//! {font_name}: SIL Open Font License 1.1, Copyright (c) The Inter Project Authors.")
    out.append("//! ASCII, Cyrillic А-я Ёё and typographic punctuation «» … — – “ ” ‘ ’ № •.")
    out.append("//! Do not edit by hand.")
    out.append("")
    out.append("use cmf_wp2_ui::Surface;")
    out.append("")
    out.append("/// Height of the line box in px (glyphs sit at y..y+HEIGHT).")
    out.append(f"pub const HEIGHT: i32 = {height};")
    out.append("")
    out.append(f"static CODES: [u16; {len(data)}] = [{codes}];")
    out.append(f"static ADV: [u8; {len(data)}] = [{advs}];")
    out.append(f"static OFF: [u16; {len(offs)}] = [{', '.join(map(str, offs))}];")
    out.append(f"static RECTS: [[u8; 4]; {len(all_rects)}] = [")
    line = "    "
    for x, y, w, h in all_rects:
        item = f"[{x},{y},{w},{h}], "
        if len(line) + len(item) > 118:
            out.append(line.rstrip())
            line = "    "
        line += item
    if line.strip():
        out.append(line.rstrip())
    out.append("];")
    out.append("")
    out.append(RUST_API)
    return "\n".join(out) + "\n"


RUST_API = r'''fn glyph(ch: char) -> usize {
    let c = ch as u32;
    let find = |c: u32| CODES.binary_search(&(c.min(0xFFFF) as u16)).ok();
    find(c)
        .or_else(|| match ch {
            '\u{2019}' => find('\'' as u32),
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

/// Draws `s` from `x`; returns the x after it.
pub fn draw(sf: &mut impl Surface, x: i32, y: i32, s: &str, c: u16) -> i32 {
    let mut x = x;
    for ch in s.chars() {
        if ch == '\n' {
            continue;
        }
        let g = glyph(ch);
        for r in &RECTS[usize::from(OFF[g])..usize::from(OFF[g + 1])] {
            sf.rect(x + i32::from(r[0]), y + i32::from(r[1]), i32::from(r[2]), i32::from(r[3]), c);
        }
        x += i32::from(ADV[g]);
    }
    x
}

/// `text` centred on `cx`.
pub fn centre(sf: &mut impl Surface, cx: i32, y: i32, text: &str, c: u16) {
    draw(sf, cx - width(text) / 2, y, text, c);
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


def png_gray(path, w, h, pixels):
    raw = b"".join(b"\x00" + bytes(row) for row in pixels)

    def chunk(t, d):
        c = struct.pack(">I", len(d)) + t + d
        return c + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 0, 0, 0, 0)
    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    open(path, "wb").write(data)


def preview(path, height, data):
    by_char = {chr(c): (a, r) for c, a, r in data}
    w = h = 466
    img = [[0] * w for _ in range(h)]

    def draw(s, x, y, c=255):
        for ch in s:
            a, rects = by_char.get(ch) or by_char["?"]
            for rx, ry, rw, rh in rects:
                for yy in range(ry, ry + rh):
                    for xx in range(rx, rx + rw):
                        px, py = x + xx, y + yy
                        if 0 <= px < w and 0 <= py < h:
                            img[py][px] = c
            x += a
        return x

    def width(s):
        return sum((by_char.get(ch) or by_char["?"])[0] for ch in s)

    def centre(y, s, c=255):
        draw(s, 233 - width(s) // 2, y, c)

    def half(y):
        d = 2 * y + 1 - 2 * 233
        v = 233 * 233 - (d * d) // 4
        return math.isqrt(max(v, 0))

    def chord(y0, y1, margin):
        dy = max(abs(y0 - 233), abs(y1 - 233))
        hh = math.isqrt(max(233 * 233 - dy * dy, 0)) - margin
        return 233 - hh, 233 + hh

    # answer screen mock
    centre(36, "assist.")
    centre(58, "облако", 128)
    text = "Привет! Вот короткий ответ на твой вопрос: чтобы включить связь с часами, открой assist. на телефоне и зажми экран — «Связь с часами»."
    lines = []
    cur = ""
    for word in text.split(" "):
        cand = word if not cur else cur + " " + word
        if width(cand) <= 400 and len(lines) < 20:
            if not cur:
                pass
            cur = cand
        else:
            lines.append(cur)
            cur = word
    if cur:
        lines.append(cur)
    y0, step, slots, margin = 100, 25, 12, 14
    for i in range(slots):
        y = y0 + i * step
        x0, x1 = chord(y, y + height, margin)
        # rewrapped per line for preview
    from_idx = 0
    rest = text
    out = []
    line_idx = 0
    while rest.strip() and len(out) < 20:
        y = y0 + line_idx * step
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
        line_idx += 1
    for i, line in enumerate(out[:slots]):
        centre(y0 + i * step, line)
    if len(out) > slots:
        centre(418, "крутите коронку", 128)
    png_gray(path, w, h, img)
    print("preview lines:", len(out), "first:", out[:3])


def main():
    font_path, ppem, out_rs = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    height, base, data = build(font_path, ppem)
    rects = sum(len(r) for _, _, r in data)
    print(f"ppem={ppem} height={height} base={base} glyphs={len(data)} rects={rects} bytes={rects * 4}")
    open(out_rs, "w", encoding="utf-8", newline="\n").write(emit_rust(height, data, font_path.replace("\\", "/").split("/")[-1]))
    if len(sys.argv) > 4:
        preview(sys.argv[4], height, data)


if __name__ == "__main__":
    main()
