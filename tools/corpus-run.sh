#!/bin/bash
set -eu
export TOKIO_WORKER_THREADS=1
bin=$(realpath "$1")
cd "$2"
for d in [0-9]*; do
    [[ -f $d/module.wasm && ! -f $d/done ]] || continue
    (
        cd "$d"
        timeout -k 3 90 "$bin" --verify-wasm module.wasm --all > calls.jsonl 2> install.err || echo $? > failed
        touch done
    )
done
