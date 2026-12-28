#!/usr/bin/env bash
# Runs the server in the foreground. Console commands can be fed through
# <dir>/cmd.txt, e.g. `echo "gamerule doMobSpawning false" >> <dir>/cmd.txt`.
set -euo pipefail
DIR="${1:?usage: run.sh <dir>}"
cd "$DIR"
: >> cmd.txt
tail -n +1 -f cmd.txt | exec java -Xms128M -Xmx384M -XX:+UseSerialGC -XX:TieredStopAtLevel=1 -jar paper.jar --nogui
