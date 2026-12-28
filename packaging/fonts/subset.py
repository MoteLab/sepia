"""Regenerate both interface faces with fonttools 4.69.1 and NotoSansSC[wght].ttf."""
import hashlib
from pathlib import Path
import sys

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

ROOT = Path(__file__).resolve().parents[2]
SOURCE_SHA256 = "a3041811a78c361b1de50f953c805e0244951c21c5bd412f7232ef0d899af0da"


def controls():
    files = (ROOT / "crates/sepia-app/src").rglob("*.rs")
    chars = set()
    for path in [*files, ROOT / "crates/sepia-core/src/lib.rs"]:
        if path.name in {"tests.rs", "benchmark.rs", "frame_bench.rs"}:
            continue
        source = path.read_text(encoding="utf-8").split("#[cfg(test)]\nmod tests {")[0]
        chars.update(ord(c) for c in source if ord(c) > 127)
    for start, end in [(0x20, 0x100), (0x2000, 0x2070), (0x3000, 0x3040), (0xFF01, 0xFF60)]:
        chars.update(range(start, end))
    return chars


def titles():
    # Keep coverage independent of any individual library or benchmark.
    chars = set()
    for codec, leads, trails in [
        ("gb2312", range(0xB0, 0xF8), range(0xA1, 0xFF)),
        ("big5", range(0xA4, 0xCA), range(0x40, 0xFF)),
    ]:
        for a in leads:
            for b in trails:
                chars.update(map(ord, bytes([a, b]).decode(codec, errors="ignore")))
    for start, end in [
        (0x100, 0x250), (0x300, 0x530), (0x1E00, 0x1F00),
        (0x3040, 0x3130), (0x31F0, 0x3200), (0x3300, 0x3400), (0xFF60, 0xFFEF),
    ]:
        chars.update(range(start, end))
    return chars


def write_face(source, name, folder, chars):
    font = TTFont(source, recalcTimestamp=False)
    options = subset.Options()
    options.name_IDs = [0, 1, 2, 3, 4, 5, 6, 8, 9, 11, 13, 14, 16, 17]
    options.name_languages = [0x409]
    sub = subset.Subsetter(options=options)
    sub.populate(unicodes=chars)
    sub.subset(font)
    instantiateVariableFont(font, {"wght": 440}, inplace=True, overlap=False)
    family = f"Sepia {name}"
    names = {
        1: family, 2: "Regular", 3: f"{family} Regular 1.0", 4: f"{family} Regular",
        6: f"Sepia{name}-Regular", 16: family, 17: "Regular",
    }
    for key, label in names.items():
        font["name"].setName(label, key, 3, 1, 0x409)
    path = ROOT / "assets" / folder / f"Sepia{name}.ttf"
    font.save(path)
    print(path.name, len(font.getBestCmap()), path.stat().st_size)


if __name__ == "__main__":
    original = Path(sys.argv[1])
    if hashlib.sha256(original.read_bytes()).hexdigest() != SOURCE_SHA256:
        sys.exit("Expected the Noto Sans SC source listed in packaging/fonts/README.md")
    write_face(original, "Interface", "interface", controls())
    write_face(original, "Titles", "fonts", titles())
