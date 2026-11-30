#!/usr/bin/env bash
# Regenerates the committed environment fixtures and their Java dumps.
# Usage: tools/xodus-fixtures/gen-fixtures.sh [scenario...]
set -euo pipefail
cd "$(dirname "$0")"
OUT=../../crates/turbine/tests/fixtures/entitystore/env
SCENARIOS=("$@")
if [ ${#SCENARIOS[@]} -eq 0 ]; then
  SCENARIOS=(empty btree-1 btree-127 btree-128 btree-129 btree-10000 btree-dups patricia patricia-v2 patricia-sparse patricia-dups big-records multi-file crash)
fi
./gradlew -q installDist
JAVA_HOME="$(./gradlew -q printJavaHome)"
export JAVA_HOME
BIN=build/install/xodus-fixtures/bin/xodus-fixtures
mkdir -p "$OUT"
for s in "${SCENARIOS[@]}"; do
  "$BIN" gen-env "$OUT/$s" "$s"
  rm -f "$OUT/$s/xd.lck"
  "$BIN" dump-log "$OUT/$s" > "$OUT/$s.log.txt"
  "$BIN" dump "$OUT/$s" > "$OUT/$s.dump.txt"
done

# Entity store fixture (M7).
E=../../crates/turbine/tests/fixtures/entitystore/entity
"$BIN" gen-entity "$E"
rm -rf "$E/xd.lck" "$E/blobs/blob-tmp-dir"
"$BIN" dump-entities "$E" > "$E.entities.txt"
"$BIN" dump "$E" > "$E.dump.txt"

# Query fixture (M8): store, entity dump and Java's results of the query set.
Q=../../crates/turbine/tests/fixtures/entitystore/query
"$BIN" gen-query "$Q"
rm -rf "$Q/xd.lck" "$Q/blobs/blob-tmp-dir"
"$BIN" dump-entities "$Q" > "$Q.entities.txt"
"$BIN" dump "$Q" > "$Q.dump.txt"
"$BIN" run-queries "$Q" ../../crates/turbine/tests/fixtures/entitystore/queries.txt > "$Q.results.txt"
