# Castcorder for Android

Castcorder is an Android app for recording together. One phone hosts a room.
Each participant records on their own device, then sends their finished
recording to the host. Lab 21 uses WireGuard over direct UDP for media and file
transfers. DERP helps phones find each other. For the earlier implementation
with DERP media fallback, see [lab 19](https://github.com/bayfitt/castcorder-android/tree/android-lab.19).

[Download the signed lab 21 APK](https://github.com/bayfitt/castcorder-releases/releases/tag/android-lab.21)
for Android 10 or later. Open **Settings → Check for updates** to find newer
builds. Lab 21 adds audio-only recording and supports recording with the
screen off.

See [the Android guide](android/README.md) for setup, recording, and build
instructions.

## License

Original Android work by bayfitt is licensed under [0BSD](LICENSE-0BSD).
[Upstream Castcorder](https://github.com/scnerd/castcorder) is available under
either [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). The vendored room
libraries and bundled artwork retain their own notices.
