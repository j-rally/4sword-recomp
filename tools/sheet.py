"""Contact sheet of frame dumps: python tools/sheet.py OUT.png START END STEP [cols]"""
import sys
from PIL import Image, ImageDraw
out, a, b, s = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
cols = int(sys.argv[5]) if len(sys.argv) > 5 else 4
fr = []
for n in range(a, b + 1, s):
    try:
        im = Image.open(f"dumps/field_{n:05d}.png").convert("RGB")
    except FileNotFoundError:
        continue
    im.thumbnail((304, 224))
    ImageDraw.Draw(im).text((4, 4), str(n), fill=(255, 0, 255))
    fr.append(im)
rows = (len(fr) + cols - 1) // cols
sheet = Image.new("RGB", (cols * 304, rows * 224))
for i, im in enumerate(fr):
    sheet.paste(im, ((i % cols) * 304, (i // cols) * 224))
sheet.save(out)
