#!/bin/bash
# Host + N guests (default 7) with fake mic and 360p15 fake camera, 1080p movie, over loopback.
# Needs a build with debug assertions (the scripted join is a debug aid), e.g.
#   CARGO_TARGET_DIR=target/perf CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_LTO=off \
#     CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_STRIP=false cargo build --release -p kinora
# usage: scripts/tv2-perf.sh <kinora-exe> <movie.mp4> [guests] [seconds]
EXE=$1; MOVIE=$2; N=${3:-7}; SECS=${4:-20}
P=$(cd "$(dirname "$0")/.." && pwd); cd "$P"
rm -rf target/xdg/p* target/ticket.txt; mkdir -p target/tmp
export KINORA_TOGETHER_LOOPBACK=1 KINORA_FAKE_MIC=sine:440 KINORA_FAKE_CAMERA=motion:640x360@15 KINORA_DEBUG_RT_AUTO=mic,cam TMPDIR=$P/target/tmp RUST_LOG=kinora=warn
env_for() { echo "XDG_CONFIG_HOME=$P/target/xdg/$1/config XDG_CACHE_HOME=$P/target/xdg/$1/cache XDG_DATA_HOME=$P/target/xdg/$1/data"; }
env $(env_for ph) KINORA_DEBUG_TOGETHER=host KINORA_DEBUG_TICKET_FILE=$P/target/ticket.txt timeout $((SECS+60)) "$EXE" "$MOVIE" > target/perf-host.log 2>&1 &
HOST=$!
for i in $(seq 1 60); do [ -s target/ticket.txt ] && break; sleep 1; done
for g in $(seq 1 $N); do
  env $(env_for pg$g) KINORA_DEBUG_TOGETHER="join:$(cat target/ticket.txt)" timeout $((SECS+50)) "$EXE" > target/perf-guest$g.log 2>&1 &
  sleep 2
done
sleep 25
tree() { { echo $1; pgrep -P $1; } | xargs; }
sample() { # utime+stime ticks and rss kB summed over a process and its children
  local t=0 r=0
  for p in $(tree $1); do
    read -r _ _ _ _ _ _ _ _ _ _ _ _ _ ut st _ < /proc/$p/stat 2>/dev/null || continue
    t=$((t+ut+st)); r=$((r+$(awk '/VmRSS/{print $2}' /proc/$p/status 2>/dev/null)))
  done; echo "$t $r"
}
PIDS=$(pgrep -fa "$EXE" | grep -v -- "--decoderd\|--decoderd-rt\|timeout" | awk '{print $1}' | tr '\n' ' ')
declare -A T0; for p in $PIDS; do T0[$p]=$(sample $p); done
sleep $SECS
HZ=$(getconf CLK_TCK); tot=0; totr=0
for p in $PIDS; do
  a=(${T0[$p]}); b=($(sample $p))
  cpu=$(( (b[0]-a[0]) * 100 / HZ / SECS )); role=guest; pgrep -fa $p >/dev/null; [ "$(tr '\0' ' ' < /proc/$p/environ | grep -c 'KINORA_DEBUG_TOGETHER=host')" = 1 ] && role=host
  echo "$role pid=$p cpu=${cpu}% rss=$((b[1]/1024)) MiB"
  tot=$((tot+cpu)); totr=$((totr+b[1]/1024))
done
echo "TOTAL cpu=${tot}% (of one core) rss=${totr} MiB over $(echo $PIDS | wc -w) processes"
pkill -f "$EXE"
