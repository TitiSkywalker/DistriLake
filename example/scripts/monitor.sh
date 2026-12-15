#!/usr/bin/env bash
# Poll the current run and print a line only when something changes.
# Exits when the latest job of the prefix is Complete or Failed.
#
#   JOB_PREFIX=myrun- POLL=60 scripts/monitor.sh
#
# Optional: TRACE_ROOT = path where the shared PVC is mounted on this machine, so the
# built-module count can be read from <TRACE_ROOT>/<job>/n*.events; without it the count
# is skipped. The exit code is 0 on completion, 1 on failure (or no job found).
set -uo pipefail
JOB_PREFIX="${JOB_PREFIX:?set JOB_PREFIX, e.g. myrun-}"
POLL="${POLL:-60}"
EVERY="${EVERY:-5}"            # count built modules every N polls
NAMESPACE="${NAMESPACE:-lean-executors}"
prev=""; n=0
while true; do
  n=$((n + 1))
  job=$(kubectl -n "$NAMESPACE" get jobs --no-headers 2>/dev/null \
        | awk -v p="$JOB_PREFIX" '$1 ~ "^"p {print $1}' | tail -1)
  if [ -z "$job" ]; then
    echo "$(date +%H:%M) no job matches $JOB_PREFIX"; sleep "$POLL"; continue
  fi
  complete=$(kubectl -n "$NAMESPACE" get job "$job" -o jsonpath='{.status.conditions[?(@.type=="Complete")].status}' 2>/dev/null)
  failed=$(kubectl -n "$NAMESPACE" get job "$job" -o jsonpath='{.status.conditions[?(@.type=="Failed")].status}' 2>/dev/null)
  pods=$(kubectl -n "$NAMESPACE" get pods -l "job-name=$job" --no-headers 2>/dev/null \
         | awk '{print $3}' | sort | uniq -c | tr '\n' ' ')
  built=""
  if [ $((n % EVERY)) -eq 0 ] && [ -n "${TRACE_ROOT:-}" ]; then
    built=$(cat "$TRACE_ROOT/$job"/n*.events 2>/dev/null | grep -c '"ev":"built"')
  fi
  line="$(date +%H:%M) job=$job pods=${pods:-?}${built:+ built=$built}"
  if [ "$line" != "$prev" ]; then echo "$line"; prev="$line"; fi
  if [ "$complete" = "True" ]; then echo "$(date +%H:%M) $job COMPLETE"; exit 0; fi
  if [ "$failed" = "True" ]; then echo "$(date +%H:%M) $job FAILED"; exit 1; fi
  sleep "$POLL"
done
