# Castcorder for Android

Add a name under **Saved rooms**, choose the room, then tap **Host selected
room** on the phone that should receive the recordings. Copy the invite into
**Join** on each guest phone. Saved names persist on the host phone. You can
rename or delete saved rooms, and hosting creates a fresh invite. Deleting a
room keeps its recordings.

**Across networks** exchanges room introductions through DERP, with Nostr and
Tor available as fallback signaling paths. Media first tries direct IPv4 UDP.
When that route is unavailable, the room's DERP server can carry the same
end-to-end encrypted WireGuard packets. **Nearby** is under construction.

Enable camera and mic on each phone. The host starts and stops the take.
Each phone saves its own camera recording. When the take stops, guests send
their videos to the host phone over the encrypted room link. **Received recordings** shows the
video after the host has verified it. Tap **Save** to add a received recording
to **Movies/Castcorder**, where it will also appear in Android photo apps.
Standalone takes save there automatically. Tap a recording to play it in
Castcorder, or press and hold it to open the Delete confirmation. Keep the
host room open while the transfer finishes.

Open **Camera settings** on your preview to choose a camera, microphone,
frame rate, recording format, or bitrate. The available frame rates follow
the selected camera and encoder at the app's recording resolution. Standalone
takes default to HEVC where Android supports the recording path, with H.264
available for compatibility. Zoom and exposure are available on cameras that
report the corresponding controls. Estimates use the selected video and audio
bitrates. **Settings** includes comparison frames and the icon pack selector.
Custom icon packs are ZIP files containing role-named PNG or WebP images such
as `camera.png`, `settings.png`, or `play.png`. Missing images use Fruit icons.

Open **Settings → App updates → View GitHub releases** to find a newer Android
APK. Download the APK, open it in Android, and accept the update prompt. The
APK for the same application ID and signing key updates the installed app and
keeps its recordings and settings.

The screen stays awake during recordings, playback, and live rooms. Rotate the
phone to switch between portrait and landscape. Tap a camera tile to focus
its video, then select a thumbnail to focus another participant.

The host phone embeds the Rust Headscale Mini room coordinator and signs the
list of peer endpoints. Each pair of phones, including two guests, opens its
own encrypted connection using the app-local Rust WireGuard library from
Private Reader. WebRTC sends live audio, video and finished recordings through
those links. Established links stay active while their participants remain
connected, even if the coordinator stops. A guest keeps its original video
locally while awaiting the host's receipt.

## Desktop UI preview

Run `python3 dev/preview.py` and open the
[development preview](http://127.0.0.1:8768). Use **Pick element** to attach
an exact target to a Codex edit. The preview uses the packaged UI assets
and a simulated room. [Preview controls and options](dev/README.md).

## Build and verify

Run the Modal build from this directory with an authenticated Modal CLI.

```sh
python3 run-modal-build.py
```

The launcher checks the credential against the build deadline plus a ten-minute
buffer. It reports status every ten minutes until the build exits. This writes
the aligned unsigned APK and build report under the parent workspace's
`.cache/castcorder/android-modal`. Sign the APK locally before installing it.

Use Rust 1.99.1, JDK 21, Android SDK Platform 36, Build Tools 36.0.0 and NDK
27.1.12297006. The checkout includes the two Headscale Mini libraries used
by the Android build under [native/vendor/headscale](native/vendor/headscale).

```sh
ANDROID_SDK_ROOT=/path/to/sdk \
  CASTCORDER_ABIS=arm64-v8a,x86_64 \
  CASTCORDER_OUT_DIR=/path/to/output \
  CASTCORDER_UNSIGNED=1 bash build.sh
```

Test the signed lab APK on disposable Android devices in Across networks mode.

```sh
CASTCORDER_QA_ONLINE=1 node tests/android/nearby-room.mjs /path/to/castcorder.apk host-serial guest-serial [second-guest-serial]
```

That test uses a debuggable APK. It checks the selected ICE endpoint and
the native WireGuard packet counters for each pairing. In Across networks
mode the native `media_status` diagnostic also reports whether STUN observed
address or port translation and whether peers have distinct public addresses.
The receiving phone must verify and acknowledge the recording. Set
`CASTCORDER_QA_SYNTHETIC_CAMERAS=1` to use synthetic audio and video in the
disposable lab. Set `CASTCORDER_QA_ONLINE=1` to exercise Across networks mode
and `CASTCORDER_QA_MEDIA_PATH=derp` to require encrypted relay packets in both
directions. For that check, allow DERP and STUN and use a lab network where
direct peer UDP is unavailable.

The Linux browser test uses three isolated Chromium profiles with synthetic
cameras and one native control process per participant. It verifies the exported
audio and video with FFmpeg and checks that guest video keeps flowing after
the coordinator exits. Set `CASTCORDER_QA_LAN_IP`
to the test computer's private IPv4 address and pass the `castcorder-control-stdio`
runner from the Modal output.

```sh
node tests/browser/nearby-flow.mjs /path/to/castcorder-control-stdio
```

The AMOLED palette and fruit artwork are from Ben's
[AMOLED High Contrast](https://github.com/bayfitt/amoled-high-contrast-theme) and
[Fruit Icon Language](https://github.com/bayfitt/fruit-icon-language) projects.
