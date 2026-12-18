# Castcorder for Android

Add a name under **Saved rooms**, choose the room, then tap **Host selected
room** on the phone that should receive the recordings. Copy the invite into
**Join** on each guest phone. Saved names persist on the host phone. You can
rename or delete saved rooms, and hosting creates a fresh invite. Deleting a
room keeps its recordings.

**Across networks** exchanges room introductions through DERP, with Nostr and
Tor available as fallback signaling paths. Media uses direct IPv4 UDP between
phones and requires a viable direct path between each pair. **Nearby** is
under construction.

Enable camera and mic on each phone. The host starts and stops the take.
Each phone saves its own camera recording. When the take stops, guests send
their videos directly to the host phone. **Received recordings** shows the
video after the host has verified it. Tap **Save** to add a received recording
to **Movies/Castcorder**, where it will also appear in Android photo apps.
Standalone video takes save there automatically. Tap **Record audio** to
capture just the microphone and save an AAC-LC file in **Music/Castcorder**.
Start the take while Castcorder is visible. Standalone audio and video keep
recording if you turn the screen off. Tap a recording to play it or press and
hold it for the Delete confirmation. Keep the host room open during transfers.

Open **Camera settings** on your preview to choose a camera, microphone,
frame rate, recording format, or bitrate. The available frame rates follow
the selected camera and encoder at the app's recording resolution. Standalone
takes default to H.264 video with AAC audio in MP4. HEVC is available on cameras
that can encode it at the selected resolution. Zoom and exposure are available on cameras that
report the corresponding controls. Estimates use the selected video and audio
bitrates. **Settings** includes comparison frames and a **Show action labels**
checkbox. The labels are on by default. Turning them off keeps the control
names available to screen readers. The deep purple interface uses physical
object icons with a recessed face while a button is held.

The screen stays awake during recordings, playback, and live rooms. Rotate the
phone to switch between portrait and landscape. Tap a camera tile to focus
its video, then select a thumbnail to focus another participant.

The host phone embeds the Rust Headscale Mini room coordinator and signs the
list of peer endpoints. Each pair of phones, including two guests, opens its
own encrypted UDP connection using the app-local Rust WireGuard library. WebRTC sends live audio, video and finished recordings through
those links. Established links stay active while their participants remain
connected, even if the coordinator stops. A guest keeps its original video
locally while awaiting the host's receipt.

## Android updates

Castcorder checks GitHub Releases daily when Android schedules an online job.
Use **Settings → Check for updates** to check on demand and allow Android to
show update alerts. An available update opens the GitHub release page, where
you can download the APK and confirm the install in Android.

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

Test the signed lab APK on disposable Android devices with a direct UDP path.

```sh
CASTCORDER_QA_ONLINE=1 node tests/android/nearby-room.mjs /path/to/castcorder.apk host-serial guest-serial [second-guest-serial]
```

That test uses a debuggable APK. It checks the selected ICE endpoint and
the native WireGuard packet counters for each pairing. In Across networks
mode the native `media_status` diagnostic also reports whether STUN observed
address or port translation and whether peers have distinct public addresses.
The receiving phone must verify and acknowledge the recording. For synthetic audio and video,
set `CASTCORDER_QA_SYNTHETIC_CAMERAS=1` when running the disposable lab.

The Linux browser test uses three isolated Chromium profiles with synthetic
cameras and one native control process per participant. It verifies the exported
audio and video with FFmpeg and checks that guest video keeps flowing after
the coordinator exits. Set `CASTCORDER_QA_LAN_IP`
to the test computer's private IPv4 address and pass the `castcorder-control-stdio`
runner from the Modal output.

```sh
node tests/browser/nearby-flow.mjs /path/to/castcorder-control-stdio
```

See the [control artwork credits](app/src/main/assets/real-controls/NOTICE.md).

## Publish an Android build

Build with `CASTCORDER_DEBUGGABLE=0`, then sign with the Castcorder key
already trusted by installed builds. Use a higher Android version code for
every release. Generate the updater metadata from that signed artifact.

```sh
python3 release-metadata.py Castcorder-VERSION.apk --tag android-VERSION \
  --build-tools /path/to/sdk/build-tools/36.0.0 --output castcorder-update.json
```

Publish the exact APK and `castcorder-update.json` as the two assets of the latest
GitHub release in the repository configured by the Android updater. Link the
versioned third-party notices from the release description. Fetch the latest
release and compare the downloaded APK's SHA-256 with the metadata before
sharing the link. Listings marked as drafts or prereleases stay outside the
updater's latest-release feed.
