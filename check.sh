#!/bin/bash
# Runs all checks. The web UI doesn't depend on the backend, so it is checked at the same time.
cd "$(dirname "$0")" || exit 1

(cd web-ui && npm run build && npm test) &
web_ui=$!

cargo fmt --check &&
    cargo clippy --all-targets -- --deny warnings &&
    cargo test
backend=$?

wait $web_ui && exit $backend
