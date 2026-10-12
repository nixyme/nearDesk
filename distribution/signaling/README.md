# nearDesk direct signaling compatibility

The deployed OSS hbbs 1.1.15 lacks the client's UDP NAT echo, IPv6/UDP/SDP fields,
and trickle ICE message. Its single-response TCP sink also closes before candidate
exchange finishes. Enabling client transport switches alone cannot fix this boundary.

This directory carries a reproducible patch against rustdesk-server revision
`9bae9f2f39d92c4b4ba2e28e089da5071897b22e`, with its hbb_common revision
`83419b6549636ee39dacef7776c473f5802e08d6`. The original Cargo.lock and dependencies
remain pinned. Upstream licensing and attribution remain intact.

```sh
python3 distribution/signaling/prepare.py target/signaling-build
cd target/signaling-build
cargo test --locked --release --lib
cargo build --locked --release --bin hbbs
cd ../..
python3 distribution/signaling/test_protocol.py target/signaling-build/target/release/hbbs
```

Linux Rust 1.85.1 is the build toolchain. Build in an isolated output directory;
do not build on the production server. The protocol test starts its own server,
uses a disposable database and key, binds TCP/UDP 49136 and adjacent server ports,
and terminates its child process on exit. It never connects to production.

Native TCP signaling with a valid WebRTC offer gets a bounded return route tied to
its TCP connection, target registration and SDP fingerprint. Candidate forwarding
requires the same session fingerprint plus the controller connection/target ID or
the registered host IP/return address. Routes expire after 60 seconds and close with
the controller connection; there are at most 4096 routes, 256 candidate messages per
route, 2048 bytes per candidate and 32 queued outbound messages. No media is relayed.
Legacy requests without the offer retain their one-response lifecycle. WebSocket
trickle support is not enabled by this patch.

Deploy only the tested `hbbs` executable. Keep a hash-verified rollback copy of the
previous binary, preserve the systemd unit, data directory and server keys, then
restart `rustdesk-hbbs` and confirm all its listeners and registration. Do not change
`hbbr` or the WebOTA service. The client default capability allowlist must only include
servers where this compatible signaling binary is deployed.
