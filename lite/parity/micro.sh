#!/usr/bin/env bash
# From the repository root, with the six-service demo running.
set -euo pipefail
out=$(mktemp -d)
echo "Results: $out"
uv venv -p 3.12 "$out/venv"
py="$out/venv/bin/python"
uv pip install --python "$py" grpcio==1.86.1 grpcio-tools==1.86.1 zstandard
"$py" -m grpc_tools.protoc -I grpc/grpc-idl/proto --python_out="$out" \
    --grpc_python_out="$out" grpc/grpc-idl/proto/v1/*.proto
export PYTHONPATH="$out"
docker build -f lite/parity/micro.Dockerfile -t pinpoint-lite:micro .

run() (
    set -e
    profile=$1 offset=$2 cpu=$3 memory=$4
    shift 4
    id=$(docker run -d -e PINPOINT_PROFILE=micro --cpuset-cpus=0,1 --cpus="$cpu" --memory="$memory" \
        --memory-swap="$memory" -v /data \
        -p "127.0.0.1:$((8080+offset)):8080" \
        -p "127.0.0.1:$((9991+offset))-$((9993+offset)):9991-9993" pinpoint-lite:micro) || exit 1
    trap 'docker rm -fv "$id" >/dev/null' EXIT
    sleep 2
    result=0
    "$py" lite/parity/micro.py "$id" "$offset" "$@" >"$out/$profile.jsonl" || result=$?
    docker exec "$id" sqlite3 -readonly /data/micro.db "PRAGMA quick_check" >"$out/$profile.check" || result=1
    grep -qx ok "$out/$profile.check" || result=1
    docker logs "$id" >"$out/$profile.log" 2>&1
    docker inspect --format '{{.State.OOMKilled}} {{.RestartCount}}' "$id" >"$out/$profile.state"
    exit "$result"
)

group() {
    phase=$1
    shift
    run "burst-$phase" 10000 2 1g "$@" &
    a=$!
    run "base-$phase" 20000 0.2 1g "$@" &
    b=$!
    run "low-$phase" 30000 0.2 768m "$@" &
    c=$!
    status=0
    for pid in "$a" "$b" "$c"; do wait "$pid" || status=1; done
    return "$status"
}

failed=0
group sweep 60 10 50 100 500 1000 || failed=1
group soak 3600 50 || failed=1
exit "$failed"
