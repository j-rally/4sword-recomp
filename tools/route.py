"""Append relative play.py-style segments to an absolute input script.
Usage: python tools/route.py OUT BASE_SCRIPT "start|count|script" ...
"""
import sys
out, base = sys.argv[1], open(sys.argv[2]).read().strip().rstrip(',')
parts = [base]
for seg in sys.argv[3:]:
    start, count, scr = seg.split('|', 2)
    start = int(start)
    for e in scr.split(','):
        f, _, b = e.partition(':')
        parts.append(f"{start + int(f)}:{b}")
open(out, 'w').write(','.join(parts))
