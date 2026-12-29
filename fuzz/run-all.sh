#!/usr/bin/env bash
# Run every fuzz target in parallel for a fixed time (default 24 hours, the
# BUILD_PLAN P7 done-criterion). Needs Linux or WSL, nightly Rust and
# cargo-fuzz:  rustup toolchain install nightly && cargo install cargo-fuzz
#
#   fuzz/run-all.sh            # 24 hours
#   fuzz/run-all.sh 600        # 10 minutes, as a quick check
#
# Crashes land in fuzz/artifacts/<target>/; logs in fuzz/logs/.
set -euo pipefail
cd "$(dirname "$0")/.."
secs="${1:-86400}"
targets=(proto_decode envelope_open olm_decrypt payload_unpad contact_card_qr locator_open media_chunk mailbox_auth contact_request)

cargo run -q -p mesh-fuzz --example seed_corpus
mkdir -p fuzz/logs
cargo +nightly fuzz build --release
for t in "${targets[@]}"; do
  # -rss_limit_mb catches unbounded allocation; -timeout catches hangs.
  cargo +nightly fuzz run --release "$t" "fuzz/corpus/$t" -- \
    -max_total_time="$secs" -rss_limit_mb=2048 -timeout=10 -max_len=262144 \
    >"fuzz/logs/$t.log" 2>&1 &
done
wait || true

status=0
for t in "${targets[@]}"; do
  if compgen -G "fuzz/artifacts/$t/*" >/dev/null; then
    echo "CRASH  $t  (see fuzz/artifacts/$t, fuzz/logs/$t.log)"; status=1
  else
    echo "ok     $t  $(grep -o 'Done [0-9]* runs' "fuzz/logs/$t.log" | tail -1)"
  fi
done
exit $status
