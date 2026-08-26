#!/usr/bin/env python3
"""Build the ARIB gaiji fallback font that ships beside the caption renderer.

A caption's characters come out of `src/b24/tables.rs`, and the ones that make
this font necessary are the additional symbols in 区85-86 and 区90-94 — the
137 additional kanji and the ~400 symbols ARIB defines past JIS X 0208. A
Japanese text font does not have them: M PLUS Rounded 1c, the family every
`.ass` this crate writes names and the one the daemon serves to the browser,
is missing 414 of the 529 the decoder can emit. What draws them today is
whatever fontconfig or the browser reaches for next, which on a developer's
machine is three fonts in three styles on one line (GNU FreeFont for 🅊, Noto
Sans CJK **HK** for 🈑, AR PL UKai — a Chinese brush face — for the additional
kanji) and on a release image is usually a row of tofu.

Thirty-seven of them cannot be reached that way at all: 92区26-31点 (the
honorifics), 92区56-85点 (the instrument abbreviations, 「(vn)」「(ob)」…) and
92区94点 (「No.」) have no Unicode codepoint — not in 5.2, which is where every
other ARIB symbol landed, and not in 17.0 either. The decoder emits ARIB
STD-B24's own Private Use Area codepoints for those, so a font that covers
U+E2A5..U+E2C2 and U+E2C9 is the only thing that can ever draw them.

So: one small font, covering exactly the codepoints the gaiji tables can
produce, stamped with the primary font's vertical metrics so a renderer sizes
both faces identically. It is a *fallback* — it is never named by anything,
it sits second in the browser's font stack and it is what fontconfig finds
when the primary comes up short.

    python3 scripts/build_gaiji_font.py --source wlcmaru2004aribu.ttf \
        --primary ../web/public/fonts/MPLUSRounded1c-Regular-v22.woff2 \
        --out-dir ../web/public/fonts

## The source

和田研中丸ゴシック2004ARIB (Unicode版) 4.43, by 和田研 and 希土類元素レアアース,
from https://sourceforge.net/projects/jis2004/files/WadaLabChuMaruGo2004ARIB/
(`wlcmaru2004aribu4430.lzh`, `7z x` it). Three reasons it is the one:

- It is a rounded gothic, which is what ARIB STD-B24 asks for and what the
  primary font already is, so a fallback glyph does not announce itself.
- Its author carried the double mapping — every gaiji reachable both at its
  Unicode codepoint and at the ARIB implementation-spec PUA codepoint — which
  is why it has the 37 that Unicode never encoded. It is the only free font
  checked that does.
- Its terms are public-domain equivalent: use, redistribute, modify, and
  bundle into other software, commercial or not, no notice required. Notice
  given anyway, in the name table and in AribGaiji-LICENSE.txt beside it.

## The metrics

`ass::DEFAULT_FONT_SIZE_RATIO` exists because libass, following VSFilter,
renders a face at `Fontsize × upem / (usWinAscent + usWinDescent)` — so a
36-unit cell is *asked for* as 36 × 1.395, the primary font's own ratio. A
fallback face with a different ratio would draw its glyphs at a different em
inside the same line: this font's source has 1.0, which would put every gaiji
on screen 39.5% too big. Scaling it to the primary's em and copying the
primary's vertical metrics wholesale makes the two faces interchangeable, and
means the one ratio in the ASS renderer stays true for both.

The browser does not need this — canvas `36px` *is* the em — but it costs
nothing there and the alternative is two numbers that have to agree.
"""

import argparse
import hashlib
import pathlib
import re
import sys

from fontTools.misc.timeTools import timestampSinceEpoch
from fontTools.ttLib import TTFont
from fontTools.ttLib.scaleUpem import scale_upem
from fontTools import subset

# What `--source` is expected to be. The build is only as reproducible as its
# input, and that input is a 2016 release off a file host: pin it, and make
# swapping it a decision someone has to type out.
SOURCE_SHA256 = "b627d26c8db099b960fad90d67f68423db990c5b498da0ca463c6943a543290a"
SOURCE_NAME = "WadaLabChuMaruGo2004ARIB 4.43 (wlcmaru2004aribu.ttf)"

FAMILY = "ARIB Gaiji"
POSTSCRIPT = "ARIBGaiji-Regular"

# Fixed, so two builds of the same inputs are the same bytes. A font's `head`
# carries a creation date whether or not anyone reads it.
BUILD_EPOCH = 1767225600  # 2026-01-01T00:00:00Z

COPYRIGHT = (
    "Subset of WadaLabChuMaruGo2004ARIB by WadaLab and RareEarth "
    "(kidoruigenso@gmail.com), released into the public domain."
)
LICENSE = (
    "The source font is free software in the public-domain sense: free to "
    "use, redistribute, modify and bundle, commercially or not, with no "
    "notice required. See AribGaiji-LICENSE.txt."
)
LICENSE_URL = "https://sourceforge.net/projects/jis2004/"
VENDOR_URL = "https://github.com/DuckFeather10086/libaribcaption-rs"

# Only these survive. The source carries a (3,2) Shift_JIS subtable whose keys
# are not Unicode at all, and a (1,0) Mac Roman one; a fallback font that
# claims codepoints it does not mean is worse than one that claims none.
KEEP_CMAP = {(3, 1), (3, 10)}


def read_table(tables_rs: pathlib.Path, name: str) -> list[int]:
    """One `pub static NAME: [u32; N] = [...]` out of tables.rs."""
    m = re.search(
        r"pub static %s: \[u32; \d+\] = \[(.*?)\];" % name, tables_rs.read_text(), re.S
    )
    if not m:
        raise SystemExit(f"{tables_rs}: no table named {name}")
    return [int(v, 0) for v in re.findall(r"0x[0-9a-fA-F]+", m.group(1))]


def gaiji_codepoints(tables_rs: pathlib.Path) -> set[int]:
    """Every codepoint the additional-symbol tables can put in a caption.

    Both columns: the Unicode one is what the decoder emits, and the PUA one
    is what other ARIB tooling emits for the same character, which costs
    almost nothing to also answer to because the two share their glyphs.
    """
    out = set()
    for name in ("ADDITIONAL_SYMBOLS_UNICODE", "ADDITIONAL_SYMBOLS_PUA"):
        out |= {cp for cp in read_table(tables_rs, name) if cp not in (0, 0xFFFD)}
    return out


def reachable_codepoints(tables_rs: pathlib.Path) -> set[int]:
    """Everything else a caption can carry: the single-byte sets, and the
    kanji plane the decoder reaches through EUC-JP rather than a table."""
    out = set()
    for name in (
        "ALPHANUMERIC_HALFWIDTH",
        "ALPHANUMERIC_FULLWIDTH",
        "ALPHANUMERIC_LATIN",
        "LATIN_EXTENSION",
        "LATIN_SPECIAL",
        "HIRAGANA",
        "KATAKANA",
        "KANA_SYMBOLS_HALFWIDTH",
        "JIS_X0201_KATAKANA",
        "JIS_X0201_KATAKANA_HALFWIDTH",
        "KANJI_SYMBOLS_HALFWIDTH",
    ):
        out |= {cp for cp in read_table(tables_rs, name) if cp not in (0, 0xFFFD)}
    for ku in range(1, 85):
        for ten in range(1, 95):
            try:
                out.add(ord(bytes([ku + 0xA0, ten + 0xA0]).decode("euc_jp")))
            except (UnicodeDecodeError, ValueError):
                pass
    return out


def stamp_names(font: TTFont, version: int, source: str) -> None:
    """Rewrite the name table from scratch.

    ASCII only: the Mac Roman records cannot hold Japanese, and a font whose
    two platforms disagree about its own name is a font fontconfig and
    CoreText disagree about.
    """
    unique = f"{FAMILY} Regular; Version {version}.000; subset of {source}"
    records = {
        0: COPYRIGHT,
        1: FAMILY,
        2: "Regular",
        3: unique,
        4: f"{FAMILY} Regular",
        5: f"Version {version}.000",
        6: POSTSCRIPT,
        11: VENDOR_URL,
        13: LICENSE,
        14: LICENSE_URL,
    }
    name = font["name"]
    name.names = []
    for name_id, value in records.items():
        value.encode("ascii")  # loud, here, rather than mojibake in a font menu
        name.setName(value, name_id, 3, 1, 0x409)
        name.setName(value, name_id, 1, 0, 0)


def stamp_metrics(font: TTFont, primary: TTFont) -> float:
    """Give the font the primary's em and vertical metrics. Returns the ratio."""
    p_head, p_os2, p_hhea = primary["head"], primary["OS/2"], primary["hhea"]
    scale_upem(font, p_head.unitsPerEm)

    os2, hhea = font["OS/2"], font["hhea"]
    os2.usWinAscent = p_os2.usWinAscent
    os2.usWinDescent = p_os2.usWinDescent
    os2.sTypoAscender = p_os2.sTypoAscender
    os2.sTypoDescender = p_os2.sTypoDescender
    os2.sTypoLineGap = p_os2.sTypoLineGap
    hhea.ascent = p_hhea.ascent
    hhea.descent = p_hhea.descent
    hhea.lineGap = p_hhea.lineGap
    return (os2.usWinAscent + os2.usWinDescent) / font["head"].unitsPerEm


def build(args) -> None:
    digest = hashlib.sha256(args.source.read_bytes()).hexdigest()
    if digest != SOURCE_SHA256 and not args.any_source:
        raise SystemExit(
            f"{args.source}: sha256 {digest}\n"
            f"expected {SOURCE_SHA256} ({SOURCE_NAME}).\n"
            "Pass --any-source to build from it anyway, and update "
            "SOURCE_SHA256/SOURCE_NAME in this script if it is the new one."
        )

    primary = TTFont(args.primary, lazy=True)
    wanted = gaiji_codepoints(args.tables)
    gaiji_count = len(wanted)
    if args.include_primary_gap:
        primary_cmap = set(primary.getBestCmap())
        wanted |= reachable_codepoints(args.tables) - primary_cmap

    # recalcTimestamp=False, or `save` stamps head.modified with the wall
    # clock and two builds of the same inputs are two different files.
    font = TTFont(args.source, recalcTimestamp=False)
    have = set(font.getBestCmap())
    missing = sorted(wanted - have)
    if missing:
        print(
            f"warning: {len(missing)} codepoints are not in the source font "
            f"and will be left to the next fallback: "
            + " ".join(f"U+{cp:04X}" for cp in missing[:8])
            + (" …" if len(missing) > 8 else ""),
            file=sys.stderr,
        )
    wanted &= have

    options = subset.Options()
    options.glyph_names = False
    options.hinting = False
    options.legacy_kern = False
    options.notdef_outline = False
    options.recalc_bounds = True
    options.recalc_average_width = True
    options.layout_features = []
    # No shaping to do: every gaiji is one fullwidth glyph at one codepoint.
    options.drop_tables += ["vhea", "vmtx", "mort", "DSIG", "gasp", "GSUB", "GPOS"]
    subsetter = subset.Subsetter(options=options)
    subsetter.populate(unicodes=wanted)
    subsetter.subset(font)

    cmap = font["cmap"]
    cmap.tables = [t for t in cmap.tables if (t.platformID, t.platEncID) in KEEP_CMAP]

    ratio = stamp_metrics(font, primary)
    stamp_names(font, args.version, SOURCE_NAME)

    head = font["head"]
    head.created = head.modified = timestampSinceEpoch(BUILD_EPOCH)
    head.fontRevision = float(args.version)
    os2 = font["OS/2"]
    os2.fsType = 0  # installable: what the source's terms actually grant
    os2.usWeightClass = 400
    os2.usWidthClass = 5
    os2.achVendID = "NONE"
    if hasattr(os2, "recalcUnicodeRanges"):
        os2.recalcUnicodeRanges(font)

    args.out_dir.mkdir(parents=True, exist_ok=True)
    # The daemon serves /fonts/ immutable, so a new build is a new name.
    stem = f"AribGaiji-Regular-v{args.version}"
    written = []
    for flavor, suffix in (("woff2", ".woff2"), (None, ".ttf")):
        font.flavor = flavor
        path = args.out_dir / (stem + suffix)
        font.save(path)
        written.append(path)

    final = set(TTFont(written[-1], lazy=True).getBestCmap())
    dropped = sorted(wanted - final)
    if dropped:
        raise SystemExit(f"subset lost {len(dropped)} codepoints: {dropped[:8]}")

    print(f"source   {args.source.name} ({SOURCE_NAME})")
    print(f"family   {FAMILY} · version {args.version}.000 · em {head.unitsPerEm}")
    print(f"metrics  winAscent+winDescent / em = {ratio:.4f} (from {args.primary.name})")
    print(f"cmap     {len(final)} codepoints, {font['maxp'].numGlyphs} glyphs")
    if gaiji_count != len(final):
        print(f"           of which the gaiji tables: {gaiji_count}")
    for path in written:
        print(f"wrote    {path} ({path.stat().st_size:,} bytes)")

    if args.proof:
        write_proof(written[-1], args.tables, args.proof)
        print(f"proof    {args.proof}")


def write_proof(
    font_path: pathlib.Path, tables_rs: pathlib.Path, out: pathlib.Path
) -> None:
    """A contact sheet of every gaiji, 区点 labelled, to look at.

    The one check that catches what no assertion does: a mapping that is right
    about the codepoint and wrong about the character.
    """
    from PIL import Image, ImageDraw, ImageFont  # optional, only for --proof

    unicode_table = read_table(tables_rs, "ADDITIONAL_SYMBOLS_UNICODE")
    cells = [
        (i // 94 + 85, i % 94 + 1, cp)
        for i, cp in enumerate(unicode_table)
        if cp not in (0, 0xFFFD)
    ]
    glyphs = ImageFont.truetype(str(font_path), 44)
    labels = ImageFont.load_default()
    cols, cell_w, cell_h = 24, 66, 78
    rows = (len(cells) + cols - 1) // cols
    image = Image.new("L", (cols * cell_w, rows * cell_h), 255)
    draw = ImageDraw.Draw(image)
    for i, (ku, ten, cp) in enumerate(cells):
        x, y = (i % cols) * cell_w, (i // cols) * cell_h
        draw.rectangle([x, y, x + cell_w - 1, y + cell_h - 1], outline=210)
        draw.text((x + cell_w // 2, y + 30), chr(cp), font=glyphs, fill=0, anchor="mm")
        draw.text((x + 3, y + cell_h - 12), f"{ku}-{ten}", font=labels, fill=120)
    image.save(out)


def main() -> None:
    here = pathlib.Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--source", type=pathlib.Path, required=True,
        help=f"{SOURCE_NAME}, extracted from its .lzh",
    )
    parser.add_argument(
        "--primary", type=pathlib.Path, required=True,
        help="the font this one falls back from; its vertical metrics are copied",
    )
    parser.add_argument("--out-dir", type=pathlib.Path, required=True)
    parser.add_argument(
        "--tables", type=pathlib.Path, default=here.parent / "src/b24/tables.rs"
    )
    parser.add_argument(
        "--version", type=int, default=1,
        help="bumped whenever the file changes: /fonts/ is served immutable, "
             "so a new build has to be a new filename",
    )
    parser.add_argument(
        "--include-primary-gap", action="store_true",
        help="also cover every other codepoint a caption can carry that the "
             "primary font lacks — which for M PLUS Rounded 1c is 1447 of the "
             "3390 JIS level-2 kanji. Costs ~430KB of woff2.",
    )
    parser.add_argument(
        "--proof", type=pathlib.Path,
        help="write a contact sheet of every gaiji here (needs Pillow)",
    )
    parser.add_argument(
        "--any-source", action="store_true",
        help="build from a source whose sha256 is not the pinned one",
    )
    build(parser.parse_args())


if __name__ == "__main__":
    main()
