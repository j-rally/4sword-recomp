"""Drive a running `FSA_SERVE=1 fsa --headless N` instance.
Usage: python tools/play.py FIELDS EVERY "0:up,30:,40:a,46:" [cols]
Writes dumps/cmd.txt, waits for completion, and makes dumps/live_sheet.png of the new frames.
"""
import os, sys, time, glob
from PIL import Image, ImageDraw

count, every, script = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
cols = int(sys.argv[4]) if len(sys.argv) > 4 else 5
while not os.path.exists("dumps/done.txt"):
    time.sleep(0.5)
time.sleep(0.2)
start = int(open("dumps/done.txt").read())
os.remove("dumps/done.txt")
with open("dumps/play_log.txt", "a") as log:  # replayable record: start field, length, script
    log.write(f"{start} {count} {script}\n")
open("dumps/cmd.tmp", "w").write(f"{count} {every}\n{script}\n")
os.replace("dumps/cmd.tmp", "dumps/cmd.txt")
while not os.path.exists("dumps/done.txt"):
    time.sleep(0.2)
time.sleep(0.2)
end = int(open("dumps/done.txt").read())
files = sorted(f for f in glob.glob("dumps/live_[0-9]*.png") if start <= int(f[-9:-4]) < end)
fr = []
for f in files:
    im = Image.open(f).convert("RGB")
    im.thumbnail((304, 224))
    ImageDraw.Draw(im).text((4, 4), f[-9:-4], fill=(255, 0, 255))
    fr.append(im)
rows = max(1, (len(fr) + cols - 1) // cols)
sheet = Image.new("RGB", (cols * 304, rows * 224))
for i, im in enumerate(fr):
    sheet.paste(im, ((i % cols) * 304, (i // cols) * 224))
sheet.save("dumps/live_sheet.png")
print(f"fields {start}..{end}, {len(fr)} frames")
