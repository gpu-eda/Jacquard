#!/usr/bin/env bash
# Spike: times FFT with each experiment on, in an order that spreads out drift.
# usage: variants.sh <jacquard> <dir with fft.gv, fft.vcd> [rounds] [edges]
set -euo pipefail
B=$1; D=$2; R=${3:-3}; E=${4:-10000}; O=$(mktemp -d)
V=("base" "JQ_EARLY=1" "JQ_WIN=30" "JQ_EARLY=1 JQ_WIN=100" "JQ_EARLY=1 JQ_WIN=30" "JQ_EARLY=1 JQ_WIN=10" "JQ_EARLY=1 JQ_WIN=30 JQ_MAXG=1500" "JQ_EARLY=1 JQ_WIN=30 JQ_MAXG=20000" "JQ_EARLY=1 JQ_WIN=30 JQ_ALWAYS=1")
for ((r=0; r<R; r++)); do
  for v in "${V[@]}"; do
    e=(); [ "$v" = base ] || read -ra e <<< "$v"
    env ${e[@]+"${e[@]}"} "$B" sim "$D/fft.gv" "$D/fft.vcd" "$O/o.vcd" 16 --backend cpu --input-vcd-scope fft \
      --inputs-at-edge old --max-clock-edges $((E * 2)) > "$O/log" 2>&1 || { tail -5 "$O/log"; exit 1; }
    t=$(sed -n 's/.*(\([0-9.]*\) us each).*/\1/p' "$O/log")
    h=$(grep -v '^\$date\|^\$version' "$O/o.vcd" | cksum | cut -d' ' -f1)
    echo "$v|$t|$h" >> "$O/all"
  done
done
for v in "${V[@]}"; do
  echo "$v: $(grep -F "$v|" "$O/all" | awk -F'|' -v v="$v" '$1==v{printf "%s ", $2; h[$3]} END{for(k in h) printf "[%s]", k}')"
done
grep -iE "merged|compiled" "$O/log" | tail -3
for v in "${V[@]}"; do
  e=(); [ "$v" = base ] || read -ra e <<< "$v"
  echo "$v $(env JQ_COUNT=1 ${e[@]+"${e[@]}"} "$B" sim "$D/fft.gv" "$D/fft.vcd" "$O/o.vcd" 16 --backend cpu --input-vcd-scope fft \
    --inputs-at-edge old --max-clock-edges 2000 2>&1 | grep COUNT | tail -1)"
done
