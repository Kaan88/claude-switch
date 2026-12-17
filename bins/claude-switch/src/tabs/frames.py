"""Package the offscreen Rust frames. Requires Pillow. No screen capture."""
import shutil
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFont

raw, out = map(Path, sys.argv[1:])
for folder in ["full", "narrow", "motion"]:
    (out / folder).mkdir(parents=True, exist_ok=True)
for name in ["OpenCode-LICENSE.txt", "README.md"]:
    shutil.copyfile(Path(__file__).with_name(name), out / name)


def join(images):
    w, h = images[0].size
    row = Image.new("RGB", (w * len(images), h))
    for i, im in enumerate(images):
        row.paste(im, (i*w, 0))
    return row


def gif(path, images):
    # One palette per loop so even the small lettering stays still.
    palette = join(images[::5]).quantize(256)
    frames = [im.quantize(palette=palette, dither=Image.Dither.NONE) for im in images]
    frames[0].save(path, save_all=True, append_images=frames[1:], duration=50, loop=0,
                   optimize=False, disposal=1)
    with Image.open(path) as check:
        duration = 0
        for i in range(check.n_frames):
            check.seek(i)
            duration += check.info["duration"]
        assert duration == 1500 and check.n_frames >= 10, path


def read(prefix, frame):
    with Image.open(raw / f"{prefix}-{frame}.png") as im:
        return im.convert("RGB")


def motion(name, images, still):
    for zoom in [1, 4]:
        def scale(im):
            return im.resize((im.width*zoom, im.height*zoom), Image.Resampling.NEAREST)
        stem = out / "motion" / f"{name}-200{'-zoom4' if zoom == 4 else ''}"
        frames = [scale(im) for im in images]
        join(frames[::3]).save(f"{stem}-10.png")
        gif(f"{stem}.gif", frames)
        scale(still).save(f"{stem}-still.png")


def export(kind, variant, theme, percent):
    prefix = f"{kind}-{variant}-{theme}-{percent}"
    dest = out / ("full" if kind == "strip" else kind) / prefix
    frames = [read(prefix, f"{i:02d}") for i in range(30)]
    still = read(prefix, "still")
    centers = [tuple(map(int, line.split())) for line in (raw / f"{prefix}.txt").read_text().splitlines()]
    r = 8*percent//100
    top = (15*percent+50)//100
    # All changes must stay inside the three independent repaint boxes.
    for im in frames[1:] + [still]:
        diff = ImageChops.difference(frames[0], im)
        for i in [0, 2, 5]:
            x = centers[i][1]
            diff.paste(0, (x-r, top, x+r, top+2*r))
        assert diff.getbbox() is None, prefix
    frames[12].save(f"{dest}.png")
    still.save(f"{dest}-still.png")
    gif(f"{dest}.gif", frames)
    if kind == "strip" and percent == 200:
        def crop(name, i, half_width):
            x = centers[i][0]
            box = (x-half_width, 26, x+half_width, 66)
            motion(f"{name}-{theme}", [im.crop(box) for im in frames], still.crop(box))
        if variant == "A":
            crop("sphere", 0, 20)
        crop(f"claude-{variant}", 2, 28 if variant == "B" else 20)


for theme in ["dark", "light"]:
    for variant in ["A", "B"]:
        for percent in [100, 150, 200]:
            for kind in ["strip", "narrow"]:
                export(kind, variant, theme, percent)


def overview(frame):
    canvas = Image.new("RGB", (1244, 532), "#f8f8f8")
    draw = ImageDraw.Draw(canvas)

    def label(x, y, text, size=16, bold=True):
        font = ImageFont.truetype("segoeuib.ttf" if bold else "segoeui.ttf", size)
        draw.text((x, y), text, font=font, fill="#202226" if bold else "#55585d")

    label(32, 20, "Tab activity", 26)
    label(995, 30, "100%    /    40 px strip", 15, False)
    for variant, y, title in [("A", 78, "Account-coloured asterisk"), ("B", 222, "Account dot and orange asterisk")]:
        label(32, y, f"{variant}     {title}")
        for i, theme in enumerate(["dark", "light"]):
            canvas.paste(read(f"strip-{variant}-{theme}-100", frame), (32, y+32+i*40))
    label(32, 372, "A     40 px tabs")
    label(360, 372, "B     40 px tabs")
    for i, theme in enumerate(["dark", "light"]):
        for j, variant in enumerate(["A", "B"]):
            canvas.paste(read(f"narrow-{variant}-{theme}-100", frame), (32+328*j, 404+40*i))
    label(710, 402, "Working", 15)
    label(810, 402, "parser, Switch (active), tests", 15, False)
    label(710, 431, "Waiting", 15)
    label(810, 431, "Review and tests", 15, False)
    label(710, 460, "Accounts", 15)
    label(810, 460, "Blue for Switch and Review, violet for Toolkit", 15, False)
    return canvas


gif(out / "00-compare.gif", [overview(f"{i:02d}") for i in range(30)])
overview("12").save(out / "00-compare.png")
overview("still").save(out / "01-reduced-motion.png")
