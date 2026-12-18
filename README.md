# Castcorder for Android

Castcorder is an Android app for recording together. One phone hosts a room.
Each participant records on their own device, then sends their finished
recording to the host. Live room media and file transfers use WireGuard with
a DERP fallback when direct UDP is unavailable.

Download the signed APK from [GitHub Releases](https://github.com/bayfitt/castcorder-android/releases).
The APK requires Android 10 or later. Open **Settings → App updates → View
GitHub releases** from the app to find newer builds.

See [the Android guide](android/README.md) for setup, recording, and build
instructions.

## License

Original Android work by bayfitt is licensed under [0BSD](LICENSE-0BSD).
[Upstream Castcorder](https://github.com/scnerd/castcorder) is available under
either [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). The vendored room
libraries and bundled artwork retain their own notices.
