#!/bin/sh
set -eu
cd "$(dirname "$0")"
mkdir -p .runtime
npm ci --ignore-scripts --no-audit
uv venv --python 3.13 --allow-existing .runtime/py
uv pip install --python .runtime/py/bin/python pinpoint-python-agent==1.1.0 flask==3.1.3
go build -o .runtime/orders orders.go
sh jvm.sh
