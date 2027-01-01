
#!/usr/bin/env python3
"""Generate Lanczos-resampled rustdownload icon PNGs from the root master PNG."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

SIZES = (256, 64)


def parse_args() -> argparse.Namespace:
    repo_root = Path(__file__).resolve().parent.parent

    parser = argparse.ArgumentParser(description=__doc__)

    parser.add_argument(
        "--source",
        type=Path,
        default=repo_root / "rustdownload.png",
        help="Master transparent PNG (default: <repo>/rustdownload.png)",
    )

    parser.add_argument(
        "--out-dir",
        type=Path,
        default=repo_root / "crates" / "lindm-ui-gpui" / "assets" / "icons",
        help="Output directory for generated icon PNGs",
    )

    return parser.parse_args()


def main() -> int:
    args = parse_args()

    source = args.source.expanduser().resolve()
    out_dir = args.out_dir.expanduser().resolve()

    if not source.is_file():
        print(f"error: master icon not found: {source}", file=sys.stderr)
        return 1

    try:
        from PIL import Image
    except ImportError:
        print(
            "error: Pillow is not installed.\n"
            "Install it with: uv pip install pillow",
            file=sys.stderr,
        )
        return 1

    try:
        out_dir.mkdir(parents=True, exist_ok=True)

        resampling = getattr(Image, "Resampling", Image).LANCZOS

        with Image.open(source) as image:
            if image.format != "PNG":
                print("error: source image must be a PNG.", file=sys.stderr)
                return 1

            rgba = image.convert("RGBA")

            if rgba.width == 0 or rgba.height == 0:
                print("error: source image has invalid dimensions.", file=sys.stderr)
                return 1

            for size in SIZES:
                resized = rgba.resize((size, size), resampling)

                output = out_dir / f"rustdownload-{size}.png"
                resized.save(output, format="PNG", optimize=True)

                print(f"Generated: {output} ({size}x{size})")

    except (OSError, ValueError) as exc:
        print(f"error: image processing failed: {exc}", file=sys.stderr)
        return 1

    finally:
        if "rgba" in locals():
            rgba.close()

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
