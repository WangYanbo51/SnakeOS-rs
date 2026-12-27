"""Create a fresh SnakeOS persistent root. Never overwrite an existing image."""
import argparse
from pathlib import Path
import tempfile

from mksource import ROOT_MAGIC, pack, paths


def build(image, locale="en_US", journal_mib=64):
    with tempfile.TemporaryDirectory(dir=image.parent) as tmp:
        root = Path(tmp)
        (root / "etc").mkdir()
        (root / "home").mkdir()
        (root / "etc/locale").write_bytes(locale.encode("ascii") + b"\n")
        pack(sorted(paths(root)), image, journal_mib, root=root, magic=ROOT_MAGIC)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path)
    parser.add_argument("--locale", choices=["en_US", "zh_CN"], default="en_US")
    parser.add_argument("--journal-mib", type=int, default=64)
    args = parser.parse_args()
    build(args.image, args.locale, args.journal_mib)
