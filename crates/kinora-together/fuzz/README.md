# Together wire fuzz target

Build the stdin harness with `cargo build --offline -p kinora-together --features fuzz-input --bin rt-wire-fuzz`.
It accepts arbitrary binary input and exercises legacy/v2 control framing, the voice datagram header,
and camera header and payload reassembly. It asserts that each successfully decoded header or
control frame re-encodes losslessly.

For example, use `afl-fuzz -n -i corpus -o findings -- target/debug/rt-wire-fuzz`
with a corpus seeded from the protocol unit tests. The harness uses the existing workspace dependencies.
