#!/usr/bin/env python3
"""Generate Lanczos-resampled rustdownload PNG and ICO assets from the root master PNG."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

EMBEDDED_SIZES = (256, 64)
HICOLOR_SIZES = (16, 24, 32, 48, 64, 128, 256, 512)
WINDOWS_ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
EXTENSION_ICON_SIZES = (16, 32, 48, 128)
DOCS_ICON_SIZE = 256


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
        default=repo_root / "crates" / "rustdownload-ui" / "assets" / "icons",
        help="Output directory for embedded UI icon PNGs",
    )
    parser.add_argument(
        "--hicolor-dir",
        type=Path,
        default=repo_root / "packaging" / "icons" / "hicolor",
        help="Output directory for Linux hicolor theme PNGs",
    )
    parser.add_argument(
        "--windows-ico",
        type=Path,
        default=repo_root / "packaging" / "windows" / "rustdownload.ico",
        help="Output path for multi-frame Windows .ico",
    )
    parser.add_argument(
        "--extension-icons-dir",
        type=Path,
        default=repo_root / "extension" / "icons",
        help="Output directory for browser extension icon PNGs",
    )
    parser.add_argument(
        "--docs-icon",
        type=Path,
        default=repo_root / "docs" / "assets" / "rustdownload-icon.png",
        help="Output path for docs site brand PNG",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()

    source = args.source.expanduser().resolve()
    out_dir = args.out_dir.expanduser().resolve()
    hicolor_dir = args.hicolor_dir.expanduser().resolve()
    windows_ico = args.windows_ico.expanduser().resolve()
    extension_icons_dir = args.extension_icons_dir.expanduser().resolve()
    docs_icon = args.docs_icon.expanduser().resolve()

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

    rgba = None
    try:
        resampling = getattr(Image, "Resampling", Image).LANCZOS

        with Image.open(source) as image:
            if image.format != "PNG":
                print("error: source image must be a PNG.", file=sys.stderr)
                return 1

            rgba = image.convert("RGBA")
            if rgba.width == 0 or rgba.height == 0:
                print("error: source image has invalid dimensions.", file=sys.stderr)
                return 1

            resized_cache = {}
            all_sizes = sorted(
                set(EMBEDDED_SIZES)
                | set(HICOLOR_SIZES)
                | set(WINDOWS_ICO_SIZES)
                | set(EXTENSION_ICON_SIZES)
                | {DOCS_ICON_SIZE}
            )
            for size in all_sizes:
                resized_cache[size] = rgba.resize((size, size), resampling)

            out_dir.mkdir(parents=True, exist_ok=True)
            for size in EMBEDDED_SIZES:
                output = out_dir / f"rustdownload-{size}.png"
                resized_cache[size].save(output, format="PNG", optimize=True)
                print(f"Generated: {output} ({size}x{size})")

            for size in HICOLOR_SIZES:
                icon_dir = hicolor_dir / f"{size}x{size}" / "apps"
                icon_dir.mkdir(parents=True, exist_ok=True)
                output = icon_dir / "rustdownload.png"
                resized_cache[size].save(output, format="PNG", optimize=True)
                print(f"Generated: {output} ({size}x{size})")

            windows_ico.parent.mkdir(parents=True, exist_ok=True)
            ico_frames = [resized_cache[size] for size in WINDOWS_ICO_SIZES]
            ico_frames[-1].save(
                windows_ico,
                format="ICO",
                sizes=[(s, s) for s in WINDOWS_ICO_SIZES],
                append_images=ico_frames[:-1],
            )
            print(f"Generated: {windows_ico} (frames: {list(WINDOWS_ICO_SIZES)})")

            extension_icons_dir.mkdir(parents=True, exist_ok=True)
            for size in EXTENSION_ICON_SIZES:
                output = extension_icons_dir / f"icon-{size}.png"
                resized_cache[size].save(output, format="PNG", optimize=True)
                print(f"Generated: {output} ({size}x{size})")

            docs_icon.parent.mkdir(parents=True, exist_ok=True)
            resized_cache[DOCS_ICON_SIZE].save(docs_icon, format="PNG", optimize=True)
            print(f"Generated: {docs_icon} ({DOCS_ICON_SIZE}x{DOCS_ICON_SIZE})")

    except (OSError, ValueError) as exc:
        print(f"error: image processing failed: {exc}", file=sys.stderr)
        return 1
    finally:
        if rgba is not None:
            rgba.close()

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
