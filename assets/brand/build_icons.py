"""Rebuild apps/desktop/src-tauri/icons from the two SVG masters in this folder.

Run from the repo root: python assets/brand/build_icons.py   (needs Pillow and pnpm)
Sizes up to 32 px use tokencup-small.svg, which has a thicker rim.
"""
import pathlib
import shutil
import subprocess
import tempfile

from PIL import Image

ROOT = pathlib.Path(__file__).resolve().parents[2]
ICONS = ROOT / "apps/desktop/src-tauri/icons"
SMALL = 32

with tempfile.TemporaryDirectory() as tmp:
    art = {}
    for name in ("tokencup", "tokencup-small"):
        out = pathlib.Path(tmp) / name
        source = ROOT / "assets/brand" / f"{name}.svg"
        subprocess.run(
            f'pnpm exec tauri icon "{source}" -o "{out}"',
            cwd=ROOT / "apps/desktop", shell=True, check=True, stdout=subprocess.DEVNULL,
        )
        art[name] = Image.open(out / "icon.png").convert("RGBA")
    shutil.copy(pathlib.Path(tmp) / "tokencup/icon.icns", ICONS / "icon.icns")

    def render(size):
        master = art["tokencup-small" if size <= SMALL else "tokencup"]
        return master.resize((size, size), Image.Resampling.LANCZOS)

    for path in ICONS.glob("*.png"):
        render(Image.open(path).width).save(path, optimize=True)
    sizes = [256, 128, 64, 48, 32, 24, 20, 16]
    frames = [render(size) for size in sizes]
    frames[0].save(ICONS / "icon.ico", sizes=[(s, s) for s in sizes], append_images=frames[1:])
