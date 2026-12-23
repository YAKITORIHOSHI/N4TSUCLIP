#!/usr/bin/env python3
"""Build the symbol list and the small fallback font for the quick panel.

Usage: python3 scripts/make-panel-assets.py FONT [FONT ...]
Each character comes from the first Noto font (SIL Open Font License) that has it.
"""
import string
import sys
import unicodedata
from pathlib import Path

from fontTools import merge, subset
from fontTools.pens.cu2quPen import Cu2QuPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.scaleUpem import scale_upem

APP = Path(__file__).resolve().parent.parent / "crates/app"
ASSETS = APP / "assets"
MONTSERRAT = APP.parent.parent / "src/fonts/Montserrat/static"

SYMBOLS = {
    "Punctuation": "– — … · • ‣ ‹ › « » ‘ ’ ‚ “ ” „ ¡ ¿ § ¶ † ‡ ‰ ′ ″ ‴ ※ © ® ™ ℠ ª º ¹ ² ³ ⁴ ⁵ ⁶ ⁷ ⁸ ⁹ ⁰ № 「 」 『 』 【 】 〔 〕 《 》 〈 〉",
    "Currency": "$ € £ ¥ ₱ ¢ ₩ ₹ ₽ ₿ ₫ ₴ ₦ ₪ ₺ ₡ ₲ ₵ ₸ ฿ ¤",
    "Math": "+ − × ÷ = ≠ ≈ ± ∓ < > ≤ ≥ ∞ √ ∛ ∑ ∏ ∫ ∂ ∆ ∇ ∈ ∉ ∋ ⊂ ⊃ ⊆ ⊇ ∪ ∩ ∅ ∧ ∨ ¬ ∀ ∃ ∴ ∵ ∝ ∠ ⊥ ∥ ≡ ≅ ∼ ¼ ½ ¾ ⅓ ⅔ ⅛ ⅜ ⅝ ⅞ % ° µ",
    "Arrows": "← ↑ → ↓ ↔ ↕ ↖ ↗ ↘ ↙ ⇐ ⇑ ⇒ ⇓ ⇔ ⇕ ↩ ↪ ↰ ↱ ↲ ↳ ↵ ↺ ↻ ⟳ ⟲ ⇄ ⇅ ⇆ ⟵ ⟶ ⟷ ➔ ➜ ➤ ▲ ▼ ◀ ▶",
    "Shapes": "■ □ ▪ ▫ ● ○ ◉ ◎ ◆ ◇ ◈ △ ▽ ◁ ▷ ★ ☆ ✦ ✧ ✶ ✱ ♠ ♣ ♥ ♦ ♡ ♢ ░ ▒ ▓ █ ▁ ▂ ▃ ▄ ▅ ▆ ▇ ─ │ ┌ ┐ └ ┘ ├ ┤ ┬ ┴ ┼ ═ ║ ╔ ╗ ╚ ╝",
    "Marks": "✓ ✔ ✗ ✘ ☐ ☑ ☒ ♩ ♪ ♫ ♬ ♭ ♮ ♯ ☀ ☁ ☂ ☎ ☕ ☺ ☻ ♀ ♂ ⚠ ⚡ ⚙ ⌘ ⌥ ⇧ ⌃ ⏎ ⌫ ⌦ ⎋ ⏏",
    "Latin": "À Á Â Ã Ä Å Æ Ç È É Ê Ë Ì Í Î Ï Ð Ñ Ò Ó Ô Õ Ö Ø Œ Š Ù Ú Û Ü Ý Ÿ Þ ẞ Ž à á â ã ä å æ ç è é ê ë ì í î ï ð ñ ò ó ô õ ö ø œ š ß ù ú û ü ý ÿ þ ž ğ ı ł ń ś ź ż č ř ě ů ő ű",
    "Greek": "Α Β Γ Δ Ε Ζ Η Θ Ι Κ Λ Μ Ν Ξ Ο Π Ρ Σ Τ Υ Φ Χ Ψ Ω α β γ δ ε ζ η θ ι κ λ μ ν ξ ο π ρ σ ς τ υ φ χ ψ ω",
}


def quadratic(font: TTFont) -> None:
    """Turn CFF outlines into TrueType ones, because the merged font holds one kind."""
    if "CFF " not in font:
        return
    glyphs, order, outlines = font.getGlyphSet(), font.getGlyphOrder(), {}
    for name in order:
        pen = TTGlyphPen(None)
        glyphs[name].draw(Cu2QuPen(pen, 1.0, reverse_direction=True))
        outlines[name] = pen.glyph()
    font["loca"], font["glyf"] = newTable("loca"), newTable("glyf")
    font["glyf"].glyphOrder, font["glyf"].glyphs = order, outlines
    del font["CFF "]
    font["maxp"].tableVersion = 0x00010000
    for field in ("maxZones", "maxTwilightPoints", "maxStorage", "maxFunctionDefs",
                  "maxInstructionDefs", "maxStackElements", "maxSizeOfInstructions",
                  "maxComponentElements"):
        setattr(font["maxp"], field, 0)
    font["maxp"].maxZones = 1
    font["post"].formatType, font["post"].extraNames, font["post"].mapping = 2.0, [], {}
    font.sfntVersion = "\0\1\0\0"


def main() -> None:
    sources = [TTFont(path, fontNumber=0) for path in sys.argv[1:]]
    if not sources:
        sys.exit(__doc__)
    rows, needed = [], set()
    for category, values in SYMBOLS.items():
        for symbol in values.split():
            rows.append(f"{symbol}\t{unicodedata.name(symbol).capitalize()}\t{category}\n")
            needed.update(map(ord, symbol))
    (ASSETS / "symbols.tsv").write_text("".join(rows), encoding="utf-8")
    faces = (ASSETS / "kaomoji.txt").read_text(encoding="utf-8")
    needed.update(ord(ch) for ch in faces if ch not in string.whitespace)
    for weight in ("Regular", "Bold"):
        needed -= set(TTFont(MONTSERRAT / f"Montserrat-{weight}.ttf").getBestCmap())
    # Montserrat Bold and Regular cover the same characters, so one fallback serves both.

    parts = []
    for number, font in enumerate(sources):
        covered = needed & set(font.getBestCmap())
        needed -= covered
        if not covered:
            continue
        options = subset.Options(layout_features=[], hinting=False, notdef_outline=True)
        options.drop_tables += ["GSUB", "GPOS", "GDEF", "BASE", "STAT", "VORG", "vhea", "vmtx"]
        cut = subset.Subsetter(options)
        cut.populate(unicodes=covered)
        cut.subset(font)
        quadratic(font)
        scale_upem(font, 1000)
        part = Path(sys.argv[number + 1]).stem
        path = Path("/tmp") / f"panel-{number}-{part}.ttf"
        font.save(path)
        parts.append(str(path))
    if needed:
        sys.exit("No font has " + " ".join(f"{chr(ch)} U+{ch:04X}" for ch in sorted(needed)))
    merged = merge.Merger().merge(parts)
    for record in merged["name"].names:
        if record.nameID in (1, 4, 6):
            record.string = "N4TSUCLIP-Symbols" if record.nameID == 6 else "N4TSUCLIP Symbols"
    merged.save(ASSETS / "symbols.ttf")
    for path in parts:
        Path(path).unlink()
    print(f"{len(rows)} symbols, {(ASSETS / 'symbols.ttf').stat().st_size} bytes of font")


if __name__ == "__main__":
    main()
