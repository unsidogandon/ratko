#!/bin/bash
set -eu
if [[ $1 == one ]]; then
    cd "$OUT/$2"
    d=$(mktemp -d)
    trap 'rm -rf "$d"' EXIT
    cp -- "$(cat path)" "$d/input.py"
    dest=$PWD
    cd "$d"
    if ! timeout 30 "$RATKO" --convert-worker 2>err || [[ ! -f module.rs ]]; then
        head -c 800 reason.txt err 2>/dev/null > "$dest/convert" || :
        exit 0
    fi
    flags=()
    if [[ -f features.txt ]]; then
        for f in $(cat features.txt); do flags+=(--cfg "$f"); done
    fi
    if ! timeout 120 rustc --edition 2024 --crate-type cdylib --target wasm32-unknown-unknown -Copt-level=0 -Cdebug-assertions=no -Cstrip=symbols -Cpanic=abort "${flags[@]}" module.rs -o module.wasm 2>err; then
        head -c 900 err > "$dest/compile"
        exit 0
    fi
    mv module.wasm "$dest/"
    exit
fi
export RATKO=$(realpath "$1") OUT=$(realpath -m "$3") TOKIO_WORKER_THREADS=1
mkdir -p "$OUT"
find "$(realpath "$2")" -name '*.py' -type f | LC_ALL=C sort | shuf --random-source=<(yes 12345678909876543210) -n 1000 > "$OUT/list"
i=0
while IFS= read -r path; do
    ((++i))
    mkdir "$OUT/$i"
    echo "$path" > "$OUT/$i/path"
done < "$OUT/list"
seq 1 "$i" | xargs -P2 -n1 bash "$0" one
