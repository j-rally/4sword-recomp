"""Widescreen research: find the float constant that limits how far the game draws to the sides.

For each candidate (address, value) in dumps/cands2.txt, load a save state in widescreen mode, scale
the constant by 1.5 with FSA_POKE, render a few fields, and measure how much the right-hand extra
strip of the last frame changed against an unpatched run. Results go to dumps/cullscan.txt.
Usage: python tools/cullscan.py STATE FIELD_END [JOBS]
"""
import os, struct, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor
from PIL import Image, ImageChops

state, end = sys.argv[1], int(sys.argv[2])
jobs = int(sys.argv[3]) if len(sys.argv) > 3 else 8
root = os.getcwd()
disc = os.path.join(root, "Legend of Zelda, The - Four Swords Adventures (USA).ciso")
exe = os.path.join(root, "target", "release", "fsa.exe")


def run(poke):
    d = tempfile.mkdtemp(prefix="cull", dir=os.path.join(root, "dumps"))
    env = dict(os.environ, FSA_WIDE="1", FSA_FIXED_TIME="1", FSA_SCALE="1", FSA_CARD="card.raw", FSA_POKE=poke)
    subprocess.run([exe, "--disc", disc, "--headless", str(end), "--load-state", os.path.abspath(state),
                    "--dump-from", str(end - 1), "--dump-every", "1"], cwd=d, env=env,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=300)
    p = os.path.join(d, "dumps", f"field_{end - 1:05}.png")
    return Image.open(p).convert("RGB") if os.path.exists(p) else None


def strip(im):
    w, h = im.size
    pad = w * 94 // 796
    return im.crop((w - pad, 0, w, h)), im.crop((0, 0, pad, h)), im.crop((pad, 0, w - pad, h))


base = run("")
br, bl, bc = strip(base)


def score(img):
    if img is None:
        return None
    r, l, c = strip(img)
    f = lambda a, b: sum(1 for p in ImageChops.difference(a, b).convert("L").getdata() if p > 24) / (a.size[0] * a.size[1])
    return f(r, br), f(l, bl), f(c, bc)


def test(line):
    a, w, fv = line.split()
    nv = struct.unpack(">I", struct.pack(">f", float(fv) * 1.5))[0]
    return a, fv, score(run(f"{a}={nv:08X}"))


cands = [l for l in open("dumps/cands2.txt").read().splitlines() if l.strip()]
with ThreadPoolExecutor(jobs) as ex, open("dumps/cullscan.txt", "w") as out:
    for a, fv, s in ex.map(test, cands):
        out.write(f"{a} {fv} {s}\n")
        out.flush()
print("done")
