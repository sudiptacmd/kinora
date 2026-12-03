#!/bin/bash
# Two real Kinora instances (host + guest, fake mic/camera, temp XDG dirs) over loopback inside a user+net
# namespace whose loopback is throttled with tc tbf after THROTTLE_AT seconds. Needs `unshare -rn` and `tc`.
# Then: scripts/tv2-stall-report.sh target/TAG-guest.log
# usage: tv2-throttled-run.sh <tag> <rate> [guest-actions]   (rate: tbf rate for lo, e.g. 1mbit; "none" = no throttle)
# env: RATE2 and RATE2_AT (seconds after start): change the throttle to RATE2 later, so a link can fall from
#      one slow speed to a slower one (the collapse is then timed from that change),
#      KINORA_EXE (a build with debug assertions; default target/debug/kinora; a release build with
#      debug assertions is the realistic one, see tv2-perf.sh), THROTTLE_AT (seconds after start, default 16), RUN_SECS, GUEST_DELAY (seconds the guest waits
#      after the ticket appears, so the host has finished probing its encoders), GUEST_AUTO (guest
#      mic/cam, default mic,cam; the throttle is one shared bucket for both directions, so a guest
#      camera's uplink eats the downlink budget: use GUEST_AUTO=mic for a realistic slow downlink).
P=$(cd "$(dirname "$0")/.." && pwd)
TAG=$1; RATE=$2; ACTIONS=${3:-}
EXE=${KINORA_EXE:-$P/target/debug/kinora}
cd $P
rm -rf target/xdg/h target/xdg/g target/ticket.txt
mkdir -p target/shots target/tmp
cat > target/inner.sh <<INNER
#!/bin/bash
cd $P
ip link set lo up
[ "$RATE" != none ] && (sleep ${THROTTLE_AT:-16}; tc qdisc add dev lo root tbf rate $RATE burst ${TBF_BURST:-32kb} latency ${TBF_LAT:-300ms}; date -u +%T.%N > $P/target/throttled-at.txt) &
[ -n "$RATE2" ] && (sleep ${RATE2_AT:-35}; tc qdisc change dev lo root tbf rate $RATE2 burst ${TBF_BURST:-32kb} latency ${TBF_LAT:-300ms}; date -u +%T.%N > $P/target/throttled-at.txt) &
export KINORA_TOGETHER_LOOPBACK=1 KINORA_FAKE_MIC=sine:440 KINORA_FAKE_CAMERA=motion:640x360@30 KINORA_DEBUG_RT_AUTO=${AUTO:-mic,cam} TMPDIR=$P/target/tmp KINORA_DEBUG_VOICE=1 RUST_LOG=kinora=info,kinora::tier=info,kinora::voice=info
(XDG_CONFIG_HOME=$P/target/xdg/h/config XDG_CACHE_HOME=$P/target/xdg/h/cache XDG_DATA_HOME=$P/target/xdg/h/data KINORA_DEBUG_SHOW="${HOST_SHOW:-}" KINORA_DEBUG_TOGETHER=host KINORA_DEBUG_ACTIONS="${HOST_ACTIONS:-}" KINORA_DEBUG_TICKET_FILE=$P/target/ticket.txt KINORA_DEBUG_CHAT="Welcome to movie night" KINORA_SCREENSHOT=$P/target/shots/${TAG}-host.png KINORA_SCREENSHOT_AT=${HOST_SHOT_AT:-30} timeout ${RUN_SECS:-70} $EXE $P/target/testmedia/movie1080.mp4 > target/${TAG}-host.log 2>&1) &
for i in \$(seq 1 60); do [ -s target/ticket.txt ] && break; sleep 1; done
sleep ${GUEST_DELAY:-0}
(KINORA_DEBUG_RT_AUTO=${GUEST_AUTO:-${AUTO:-mic,cam}} XDG_CONFIG_HOME=$P/target/xdg/g/config XDG_CACHE_HOME=$P/target/xdg/g/cache XDG_DATA_HOME=$P/target/xdg/g/data KINORA_DEBUG_SHOW="${GUEST_SHOW:-}" KINORA_DEBUG_TOGETHER="join:\$(cat target/ticket.txt)" KINORA_DEBUG_ACTIONS="$ACTIONS" KINORA_SCREENSHOT=$P/target/shots/${TAG}-guest.png KINORA_SCREENSHOT_AT=${GUEST_SHOT_AT:-25} timeout ${RUN_SECS:-70} $EXE > target/${TAG}-guest.log 2>&1) &
wait
INNER
chmod +x target/inner.sh
unshare -rn bash target/inner.sh
