#!/bin/bash
# every 2 s: unix time, used MiB, number of lean processes
while :; do echo "$(date +%s) $(free -m | awk '/Mem/{print $3}') $(pgrep -c -x lean)"; sleep 2; done
