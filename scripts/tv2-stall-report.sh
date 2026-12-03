#!/bin/bash
# usage: analyze.sh <guest.log>  -> stalls after first switch
L=$1
awk '/quality switched/ && !s {s=1; print "first switch:", $0; next} s && /video stall/ {print}' $L | sed 's/.*gap_ms=\([0-9]*\).*/\1/' | sort -n | awk '{a[NR]=$1} END {print "stalls after first switch:", NR, "max_ms:", a[NR]+0}'
