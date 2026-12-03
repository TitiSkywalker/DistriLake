#!/bin/bash
# Fan-out throughput on this host: one builder uploads an N-MB artifact, K clients fetch it,
# repeated R times; Python (HTTP coordinator.py + urllib) vs Rust (dl-coordinator + dl-lean).
set -eu
D=/data/liguchan/Lean/DistriLake; MB=${MB:-50}; K=${K:-7}; R=${R:-5}
T=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf $T' EXIT
cat > $T/fakelean <<F
#!/bin/bash
o=; for ((k=1;k<=\$#;k++)); do a=\${!k}; n=\$((k+1)); [ "\$a" = -o ] && o=\${!n}; done
mkdir -p "\$(dirname "\$o")"; head -c $((MB << 20)) /dev/zero > "\$o"
F
chmod +x $T/fakelean
bench() {   # impl
  local impl=$1 port=$((20000 + RANDOM % 5000)) lean
  if [ $impl = rust ]; then
    $D/distrilake-rs/target/release/dl-coordinator --listen 127.0.0.1:$port --events $T/ev.$impl --slots 1 2>/dev/null &
    lean=$D/distrilake-rs/target/release/dl-lean
  else
    python3 $D/distrilake/coordinator.py 127.0.0.1 $port $T/store.$impl $T/ev.$impl 2>/dev/null &
    lean=$D/distrilake/wrapper.py
  fi
  sleep 0.5
  local total=0
  for r in $(seq $R); do
    m=M$r
    env DL_REAL_LEAN=$T/fakelean DL_NODE=b DL_COORD=127.0.0.1:$port DL_URL=http://127.0.0.1:$port \
      DL_SLOT_DIR=$T/slots.b DL_COMPILE_LOG=$T/log $lean $T/$m.lean -o $T/b/lib/lean/$m.olean >/dev/null
    s=$(date +%s.%N)
    for c in $(seq $K); do
      env DL_REAL_LEAN=$T/fakelean DL_NODE=c$c DL_COORD=127.0.0.1:$port DL_URL=http://127.0.0.1:$port \
        DL_SLOT_DIR=$T/slots.c$c DL_COMPILE_LOG=$T/log $lean $T/$m.lean -o $T/c$c/lib/lean/$m.olean >/dev/null &
    done
    wait $(jobs -p | tail -n $K)
    e=$(date +%s.%N); total=$(echo "$total + $e - $s" | bc)
  done
  kill %1 2>/dev/null || true; wait 2>/dev/null || true
  echo "$impl: $K clients x $MB MB fetch, mean $(echo "scale=3; $total / $R" | bc) s per round = $(echo "scale=0; $K * $MB * 8 * $R / $total / 1000" | bc) Gbit/s aggregate"
}
bench python
bench rust
