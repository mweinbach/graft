#!/usr/bin/env python3
"""Builds assets/fonts/GraftIcons.ttf from the square SVGs in assets/icons (needs fonttools).

Glyphs sit at U+E000 onwards in file-name order; `--blood PATH` writes the matching constants."""
import pathlib, re, sys
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.cu2quPen import Cu2QuPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.svgLib.path import parse_path

root = pathlib.Path(__file__).resolve().parent.parent
UPM = 1600
names, glyphs, cmap = [".notdef"], {".notdef": TTGlyphPen(None).glyph()}, {}
consts = []
for i, svg in enumerate(sorted((root / "assets/icons").glob("*.svg"))):
    name = svg.stem
    pen = TTGlyphPen(None)
    text = svg.read_text()
    scale = UPM / float(re.search(r'viewBox="0 0 ([\d.]+)', text)[1])
    out = TransformPen(Cu2QuPen(pen, 1.0, reverse_direction=True), (scale, 0, 0, -scale, 0, UPM - 200))
    for path in re.findall(r"<path[^>]*>", text):
        # A glyph has one ink, so faint shading layers are left out.
        if "opacity" not in path:
            parse_path(re.search(r'\bd="([^"]+)"', path)[1], out)
    names.append(name)
    glyphs[name] = pen.glyph()
    cmap[0xE000 + i] = name
    consts.append((name, 0xE000 + i))
fb = FontBuilder(UPM, isTTF=True)
fb.setupGlyphOrder(names)
fb.setupCharacterMap(cmap)
fb.setupGlyf(glyphs)
fb.setupHorizontalMetrics({n: (UPM, getattr(glyphs[n], "xMin", 0)) for n in names})
fb.setupHorizontalHeader(ascent=UPM - 200, descent=-200)
fb.setupNameTable({"familyName": "Graft Icons", "styleName": "Regular", "psName": "GraftIcons-Regular"})
fb.setupOS2(sTypoAscender=UPM - 200, sTypoDescender=-200, usWinAscent=UPM - 200, usWinDescent=200, sCapHeight=UPM - 400, sxHeight=UPM - 600)
fb.setupPost()
fb.save(root / "assets/fonts/GraftIcons.ttf")
if "--blood" in sys.argv:
    out = ["/// Glyphs of assets/fonts/GraftIcons.ttf. Written by tools/icon_font.py; do not edit.", "namespace graft.icons", ""]
    out += [f'pub const {n.replace("-", "_").upper()}: str = "\\u{{{c:x}}}"' for n, c in consts]
    pathlib.Path(sys.argv[sys.argv.index("--blood") + 1]).write_text("\n".join(out) + "\n")
print(len(consts), "icons")
