# Castcorder Android room control

This crate provides the Android JNI room-control bridge and a Linux JSONL
runner. The phone that calls `host` is the only coordinator. It binds a TCP
listener to the selected private Wi-Fi or hotspot IPv4 address. The copied
`castroom-v3-…` invitation is Ed25519-signed and contains the room ID,
separate Noise and WireGuard public keys, a 256-bit admission secret, and a
four-hour limit for new joins. Nearby invitations include the host address and
subnet. Across-network invitations pin the chosen HTTPS DERP server instead.

After joining, guests receive a host-signed Headscale Mini room grant and
publish a device-signed, fresh announcement. The host runs the shared signed
`control-proto::room::Directory` and checks each announcement against the
accepted TCP source address and the invited subnet. Further calls use a new
Noise `NK` stream pinned to the host key, a random per-device credential, and
a fresh signed announcement. Across networks, Rust DERP delivers these same
encrypted control messages. STUN discovers each peer's public endpoint on the
same UDP socket used by WireGuard. Signaling messages are limited
to 32 KiB and delivered through bounded in-memory queues. Only the host can
change take state; `stop` retains the active take ID so guests can match it to
their recording. Presence and room state stay in memory.

Each phone starts its own WireGuard links using `wg-link::room::RoomLink`
with routes from the signed roster. WebView sends its WebRTC datagrams to a
UDP endpoint on the same phone. The Rust link tries direct UDP to the intended
peer first. Across networks rooms can send the encrypted WireGuard datagrams
through DERP when the direct route fails. Host control requests carry signaling
and room state. An authenticated link keeps its original peer key
and endpoint until the participating apps close the session, even after fresh
coordinator announcements stop.

## Native API

The exported JNI function is
`com.bayfitt.castcorder.MainActivity.nativeControl(String)`. It accepts JSON
operations:

```json
{"op":"host","ip":"192.168.1.20","prefix":24,"name":"Host"}
{"op":"host","online":true,"name":"Host"}
{"op":"join","invite":"castroom-v3-…","name":"Guest"}
{"op":"poll"}
{"op":"signal","to":"<peer id>","message":{"kind":"description","description":{"type":"offer","sdp":"…"}}}
{"op":"media_open","peer":"<peer id>"}
{"op":"media_status"}
{"op":"take","state":"start"}
{"op":"take","state":"stop"}
{"op":"leave"}
```

Success responses include `id`, `hostId`, `roomId`, `peers`, `signals`, and
`take`; hosting also returns `invite`. Failures return an actionable `error`.
The host IP and prefix are required so Android can select the correct Wi-Fi or
local-hotspot interface. Android may call the read-only
`{"op":"inspect_invite","invite":"castroom-v3-…"}` helper first. It verifies
the signature and expiry and returns whether the room is online or needs a
matching local Android `Network`. `media_open` returns the local UDP endpoint for the named
peer. `media_status` returns WireGuard authentication and traffic counters.

## Linux runner

Build with `cargo build --locked --features stdio-runner --bin
castcorder-control-stdio`, then run `target/debug/castcorder-control-stdio`
with no arguments. It reads one JSON request per stdin line and writes and
flushes one response per line. Keeping the process open keeps the local room
state alive. The runner uses the same control engine as the JNI library.

The runtime uses the vendored Headscale Mini `control-proto` and `wg-link`
crates. Cargo resolves their dependencies using the native crate’s lockfile. The Android build produces
`libcastcorder_native.so` for each selected ABI.
