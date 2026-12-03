"""Send a one-line command (save FILE, load FILE, gba MASK, quit) to a serve-mode instance."""
import os, sys, time
while not os.path.exists("dumps/done.txt"):
    time.sleep(0.2)
os.remove("dumps/done.txt")
open("dumps/cmd.tmp", "w").write(" ".join(sys.argv[1:]) + "\n")
os.replace("dumps/cmd.tmp", "dumps/cmd.txt")
if sys.argv[1] != "quit":
    while not os.path.exists("dumps/done.txt"):
        time.sleep(0.1)
    print("at field", open("dumps/done.txt").read())
