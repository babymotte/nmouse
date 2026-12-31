#!/bin/bash
# Checks that a container of the given image starts and serves the web UI. That finds what is missing
# in the image, which building it doesn't.
set -euo pipefail

container=$(docker run -d -p 127.0.0.1::8080 "$1")
trap 'docker logs "$container"; docker rm -f "$container" >/dev/null' EXIT
address=$(docker port "$container" 8080)

get() {
    curl -fsS --max-time 5 --retry 15 --retry-delay 1 --retry-all-errors "http://$address$1"
}
get / | grep 'id="root"'
get /api/v1/session | grep -q '"token":"'
