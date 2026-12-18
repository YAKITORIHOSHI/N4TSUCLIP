"""Build the desktop emoji atlas from Noto Color Emoji and Unicode emoji-test.txt."""

import argparse
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("font", type=Path)
    parser.add_argument("emoji_test", type=Path)
    args = parser.parse_args()

    entries = []
    group = ""
    for line in args.emoji_test.read_text(encoding="utf-8").splitlines():
        if line.startswith("# group: "):
            group = line.removeprefix("# group: ")
        elif "; fully-qualified" in line:
            symbol, _version, name = line.split("#", 1)[1].strip().split(maxsplit=2)
            entries.append((symbol, name, group))
    assert len(entries) == len({entry[0] for entry in entries}) > 3900

    columns, cell = 64, 32
    atlas = Image.new("RGBA", (columns * cell, ((len(entries) + columns - 1) // columns) * cell))
    font = ImageFont.truetype(args.font, 109, layout_engine=ImageFont.Layout.RAQM)
    for index, (symbol, _, _) in enumerate(entries):
        glyph = Image.new("RGBA", (136, 128))
        ImageDraw.Draw(glyph).text((0, 0), symbol, font=font, embedded_color=True)
        bounds = glyph.getbbox()
        assert bounds, symbol
        glyph = glyph.crop(bounds)
        glyph.thumbnail((cell - 2, cell - 2), Image.Resampling.LANCZOS)
        x = index % columns * cell + (cell - glyph.width) // 2
        y = index // columns * cell + (cell - glyph.height) // 2
        atlas.paste(glyph, (x, y))

    root = Path(__file__).resolve().parents[1]
    (root / "crates/core/assets/emoji.tsv").write_text(
        "".join("\t".join(entry) + "\n" for entry in entries), encoding="utf-8"
    )
    atlas.save(root / "crates/app/assets/emoji.png", optimize=True)


if __name__ == "__main__":
    main()
