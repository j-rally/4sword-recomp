#!/bin/bash
# Build the program and put it in dist/ as a zip to send to the people you play with.
# The zip has the program and a guide only: no disc image, saves or keys. The program contains
# code translated from the game, so share it only privately with people who own the game.
set -e
cd "$(dirname "$0")/.."
cargo build --release
out=dist/FourSwords
rm -rf "$out" dist/FourSwords.zip
mkdir -p "$out"
cp target/release/fsa.exe "$out/FourSwords.exe"
cp docs/PLAYING.txt "$out/README.txt"
powershell -NoProfile -Command "Compress-Archive -Path '$out' -DestinationPath 'dist/FourSwords.zip'"
ls -la dist/FourSwords.zip
