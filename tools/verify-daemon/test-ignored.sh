#!/usr/bin/env bash
# Each isolated suite must actually execute its single ignored test.
set -euo pipefail
cargo test --locked "$@" -- --ignored --exact |
  awk '{ print } /^test result: ok\. 1 passed;/ { passed=1 }
       END { if (!passed) { print "Expected one successful ignored test"; exit 1 } }'
