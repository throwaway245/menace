#!/usr/bin/env bash
# Sets up a minimal Paper 1.20.1 test server for the Menace client.
# Usage: setup.sh <dir> [paper.jar]
#   - superflat world (bedrock, dirt, grass), no structures
#   - no natural spawning (doMobSpawning off, spawn-limits 0), but mobs are still
#     tracked: Paper stops sending mobs to clients when spawn-monsters/animals are false
#   - offline mode, test player "Menace" as op
set -euo pipefail
DIR="${1:?usage: setup.sh <dir> [paper.jar]}"
JAR="${2:-$DIR/paper.jar}"
mkdir -p "$DIR"
[ -f "$JAR" ] || { echo "missing $JAR (download Paper 1.20.1 build 196 from fill-data.papermc.io)"; exit 1; }
[ "$JAR" = "$DIR/paper.jar" ] || cp "$JAR" "$DIR/paper.jar"
echo "eula=true" > "$DIR/eula.txt"
cat > "$DIR/server.properties" <<'PROPS'
online-mode=false
server-port=25565
level-name=world
level-type=minecraft\:flat
generator-settings={"layers":[{"block":"minecraft:bedrock","height":1},{"block":"minecraft:dirt","height":2},{"block":"minecraft:grass_block","height":1}],"biome":"minecraft:plains"}
generate-structures=false
spawn-monsters=true
spawn-animals=true
spawn-npcs=false
spawn-protection=0
view-distance=4
simulation-distance=3
max-players=4
difficulty=easy
gamemode=creative
enable-command-block=true
enable-query=false
enable-rcon=false
motd=Menace minimal
PROPS
UUID=$(python3 -c "import uuid,hashlib;print(uuid.UUID(bytes=hashlib.md5(b'OfflinePlayer:Menace').digest(),version=3))")
printf '[{"uuid":"%s","name":"Menace","level":4,"bypassesPlayerLimit":false}]\n' "$UUID" > "$DIR/ops.json"
echo "ops.json: Menace ($UUID)"
echo "Start with: tools/minimal-server/run.sh $DIR"
