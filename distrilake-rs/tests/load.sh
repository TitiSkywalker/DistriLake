#!/bin/bash
# Load test reproducing run 3: N nodes x J concurrent waiting requests on a wide DAG, with the
# coordinator started under a low soft fd limit (it must lift it) and clients retrying.
# Checks every module built once, every request answered, compile log lines intact.
set -eu
B=$(cd "$(dirname "$0")/.." && pwd)/target/release
N=${N:-8}; J=${J:-64}; M=${M:-400}
T=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf $T' EXIT
cat > $T/fakelean <<'F'
#!/bin/bash
o=; for ((k=1;k<=$#;k++)); do a=${!k}; n=$((k+1)); [ "$a" = -o ] && o=${!n}; done
mkdir -p "$(dirname "$o")"; head -c 200000 /dev/urandom > "$o"; sleep 0.0$((RANDOM % 9 + 1)); echo ok
F
chmod +x $T/fakelean
port=$((21000 + RANDOM % 4000))
( ulimit -Sn 256; exec $B/dl-coordinator --listen 127.0.0.1:$port --events $T/ev.jsonl --slots 8 ) 2>$T/coord.log &
sleep 0.3
# each node fires J requests at once (like Lake's job pool), M modules in total, no deps
for n in $(seq $N); do
  ( seq $M | xargs -P $J -I{} env DL_REAL_LEAN=$T/fakelean DL_NODE=n$n DL_COORD=127.0.0.1:$port \
      DL_COMPILE_LOG=$T/c.n$n $B/dl-lean $T/M{}.lean -o $T/n$n/lib/lean/M{}.olean \
      > $T/out.n$n 2> $T/err.n$n ) &
done
wait $(jobs -p | tail -n $N)
puts=$(grep -c '"put"' $T/ev.jsonl); gets=$(grep -c '"get"' $T/ev.jsonl)
oks=$(cat $T/out.n* | grep -c '^ok$')
lines=$(cat $T/c.n* | wc -l)
python3 -c "import json,glob; [json.loads(l) for f in glob.glob('$T/c.n*') if not f.endswith('notes') for l in open(f)]"
head -2 $T/coord.log
echo "puts $puts (want $M), gets $gets (want $(( M * (N - 1) ))), replayed ok $oks (want $(( M * N ))), log lines $lines, stderr bytes $(cat $T/err.n* | wc -c), retries $(cat $T/c.n*.notes 2>/dev/null | wc -l)"
[ $puts = $M ] && [ $gets = $(( M * (N - 1) )) ] && [ $oks = $(( M * N )) ] && [ $lines = $M ] && [ ! -s $T/err.n1 ]
echo "load: ok"
