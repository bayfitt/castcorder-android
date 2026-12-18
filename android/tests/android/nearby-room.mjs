import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { setTimeout as delay } from "node:timers/promises";
import { pathToFileURL } from "node:url";

const [apk, hostSerial, ...guestSerials] = process.argv.slice(2);
const adbBinary = process.env.ADB || "adb";
const syntheticCameras = process.env.CASTCORDER_QA_SYNTHETIC_CAMERAS === "1";
const requestedOnlineMode = process.env.CASTCORDER_QA_ONLINE;
const expectedMediaPath = process.env.CASTCORDER_QA_MEDIA_PATH || "auto";
const appId = "com.bayfitt.castcorder";
const appOrigin = "https://appassets.androidplatform.net";

function adb(serial, ...args) {
  return execFileSync(adbBinary, ["-s", serial, ...args], {
    encoding: "utf8",
    timeout: 30000,
  }).trim();
}

export async function until(name, test, timeout = 30000) {
  const deadline = Date.now() + timeout;
  do {
    const value = await test();
    if (value) return value;
    await delay(250);
  } while (Date.now() < deadline);
  throw new Error(`Timed out waiting for ${name}`);
}

export class WebPage {
  constructor(websocket) {
    this.websocket = websocket;
    this.id = 0;
    this.pending = new Map();
    websocket.addEventListener("message", ({ data }) => {
      const message = JSON.parse(data);
      const pending = this.pending.get(message.id);
      if (pending) {
        this.pending.delete(message.id);
        clearTimeout(pending.timer);
        if (message.error) pending.reject(new Error(message.error.message));
        else pending.resolve(message.result);
      }
    });
  }

  request(method, params = {}) {
    const id = ++this.id;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`WebView timed out on ${method}`));
      }, 15000);
      this.pending.set(id, { resolve, reject, timer });
      this.websocket.send(JSON.stringify({ id, method, params }));
    });
  }

  async evaluate(fn, ...args) {
    const expression = `(${fn})(${args.map((arg) => JSON.stringify(arg)).join(",")})`;
    const result = await this.request("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true, userGesture: true });
    if (result.exceptionDetails) {
      const error = result.exceptionDetails.exception;
      throw new Error(error?.description || result.exceptionDetails.text);
    }
    return result.result.value;
  }

  async input(selector, value) {
    return this.evaluate((query, text) => {
      const field = document.querySelector(query);
      field.value = text;
      field.dispatchEvent(new Event("input", { bubbles: true }));
      field.dispatchEvent(new Event("change", { bubbles: true }));
    }, selector, value);
  }

  async click(selector) {
    await until(selector, () => this.evaluate((query) => {
      const element = document.querySelector(query);
      if (!element || element.disabled || !element.getClientRects().length) return false;
      element.click();
      return true;
    }, selector));
  }

  async directPeers() {
    return this.evaluate(async () => {
      let count = 0;
      for (const peer of window.testPeers || []) {
        if (peer.getConfiguration().iceServers.length !== 0) throw new Error("Unexpected ICE server");
        if (peer.connectionState !== "connected") continue;
        const endpoint = JSON.parse(window.RoomNative.call(JSON.stringify({op: "media_open", peer: peer.peerId})));
        if (!endpoint.ok) throw new Error("Connected WebRTC peer has no app-local WireGuard endpoint");
        const stats = await peer.getStats();
        const selected = new Set();
        for (const row of stats.values()) {
          if (row.type === "transport" && row.selectedCandidatePairId) selected.add(row.selectedCandidatePairId);
        }
        if (!selected.size) {
          for (const row of stats.values()) {
            if (row.type === "candidate-pair" && row.nominated && row.state === "succeeded") selected.add(row.id);
          }
        }
        let hasDirectTransport = false;
        for (const id of selected) {
          const pair = stats.get(id);
          const local = stats.get(pair?.localCandidateId);
          const remote = stats.get(pair?.remoteCandidateId);
          if (!local || !remote) continue;
          if (local.candidateType === "relay" || remote.candidateType === "relay") {
            throw new Error("A media path used a relay");
          }
          if (remote.port !== endpoint.port || ((remote.address || remote.ip) && (remote.address || remote.ip) !== endpoint.ip)) {
            throw new Error("Selected WebRTC path bypassed the phone's WireGuard endpoint");
          }
          hasDirectTransport = true;
        }
        if (hasDirectTransport) count++;
      }
      return count;
    });
  }

  state(selector) {
    return this.evaluate((query) => !!document.querySelector(query), selector);
  }

  peerDiagnostics() {
    return this.evaluate(async () => ({
      status: document.querySelector('#room-status')?.textContent,
      wireguard: JSON.parse(window.RoomNative.call(JSON.stringify({op: "media_status"}))),
      videoElements: [...document.querySelectorAll('video')].map((video) => ({
        local: video.id === 'local-preview', width: video.videoWidth, ready: video.readyState, paused: video.paused,
        tracks: video.srcObject?.getTracks().map((track) => [track.kind, track.readyState, track.muted]),
      })),
      peers: await Promise.all((window.testPeers || []).map(async (peer) => {
        const stats = await peer.getStats();
        const candidates = [...stats.values()].filter((row) => row.type.endsWith('-candidate') || row.type === 'candidate-pair');
        const media = [...stats.values()].filter((row) => row.type === 'inbound-rtp' || row.type === 'outbound-rtp');
        return {
          connection: peer.connectionState,
          signaling: peer.signalingState,
          ice: peer.iceConnectionState,
          gathering: peer.iceGatheringState,
          localDescription: peer.localDescription?.type,
          remoteDescription: peer.remoteDescription?.type,
          candidates: candidates.map((row) => [row.type, row.candidateType || row.state]),
          transceivers: peer.getTransceivers().map((item) => [item.receiver.track.kind, item.currentDirection, item.sender.track?.readyState]),
          media: media.map((row) => [row.type, row.kind, row.packetsReceived ?? row.packetsSent, row.framesDecoded ?? row.framesEncoded]),
        };
      })),
    }));
  }

  wireGuardPeers() {
    return this.evaluate((expectedPath) => {
      const status = JSON.parse(window.RoomNative.call(JSON.stringify({op: "media_status"})));
      if (status.ok === false && status.error === "Native room state is busy or unavailable") {
        return 0;
      }
      if (!status.ok || status.transport !== "wireguard" || typeof status.relay !== "boolean") {
        throw new Error("Native media transport must use WireGuard");
      }
      return status.links.filter(({ ready, path, sent, received, relaySent, relayReceived }) => {
        if (!ready || sent <= 0 || received <= 0) return false;
        if (path === "derp") {
          return expectedPath !== "direct" && status.relay && relaySent > 0 && relayReceived > 0;
        }
        return expectedPath !== "derp" && (path === "direct" || (path === undefined && !status.relay));
      }).length;
    }, expectedMediaPath);
  }

  async observePeers() {
    assert(await this.evaluate(() => {
      window.testPeers = [];
      const Original = window.RTCPeerConnection;
      window.RTCPeerConnection = new Proxy(Original, { construct(target, args) {
        const peer = Reflect.construct(target, args);
        window.testPeers.push(peer);
        return peer;
      }});
      return Array.isArray(window.testPeers);
    }), "Could not observe browser peer connections");
  }
}

async function startHostedRoom(phone, participantName) {
  const savedRooms = await phone.state("#room-profile-name");
  const online = savedRooms ? requestedOnlineMode !== "0" : requestedOnlineMode === "1";
  if (savedRooms && !online) throw new Error("Nearby rooms are under construction in this build. Run the across-networks test.");
  const mode = online ? "#room-mode-online" : "#room-mode-nearby";
  if (await phone.state(mode)) await phone.click(mode);
  if (savedRooms) {
    await phone.input("#room-profile-name", `Test room ${Date.now()}`);
    await phone.click("#add-room-profile");
  }
  await phone.input("#participant-name", participantName);
  await phone.click("#host-room");
}

export async function verifyNearbyRoom(host, ...guests) {
  assert(guests.length > 0);
  const phones = [host, ...guests];
  await startHostedRoom(host, "Host");
  let invitation;
  try {
    invitation = await until("host room code", () => host.evaluate(() =>
      document.querySelector("#invite-value")?.textContent?.match(/castroom-[A-Za-z0-9_-]+/)?.[0]));
  } catch (error) {
    const status = await host.evaluate(() => document.querySelector('#room-status')?.textContent);
    throw new Error(`${error.message}. Host status was “${status}”.`, { cause: error });
  }
  for (const [index, guest] of guests.entries()) {
    await guest.input("#participant-name", `Guest ${index + 1}`);
    await guest.input("#invite-code", invitation);
    await guest.click("#join-room");
  }
  for (const phone of phones) {
    const needsCamera = await phone.evaluate(() => {
      const preview = document.querySelector("#local-preview");
      return !preview?.srcObject?.getVideoTracks().some((track) => track.enabled && track.readyState === "live");
    });
    if (needsCamera) await phone.click("#camera-toggle");
  }
  try {
    await until("all direct WebRTC paths", async () => {
      const counts = await Promise.all(phones.map((phone) => Promise.all([phone.directPeers(), phone.wireGuardPeers()])));
      return counts.every(([webrtc, wireguard]) => webrtc === guests.length && wireguard === guests.length);
    });
    await until("live video from every remote phone", async () => {
      const counts = await Promise.all(phones.map((phone) => phone.evaluate(() =>
        [...document.querySelectorAll('.remote-card video')].filter((video) => video.videoWidth > 0).length)));
      return counts.every((count) => count === guests.length);
    });
  } catch (error) {
    const diagnostics = await Promise.allSettled(phones.map((phone) => phone.peerDiagnostics()));
    throw new Error(`${error.message}. Peer states ${JSON.stringify(diagnostics)}`, { cause: error });
  }
  console.log(`${phones.length} peers exchanged live video through authenticated Rust WireGuard links with bidirectional packet counts and zero ICE servers.`);
  await host.click("#take-control");
  await until("camera recordings on every peer", async () =>
    (await Promise.all(phones.map((phone) => phone.state('#local-camera-card[data-state="recording"]')))).every(Boolean));
  await delay(3500);
  await host.click("#take-control");
  await until("verified videos on the host", async () => await host.evaluate(() =>
    document.querySelectorAll('#received-recordings [data-state="verified"]').length) === guests.length, 45000);
  await until("delivery acknowledged on each guest", async () =>
    (await Promise.all(guests.map((guest) => guest.state('#local-recordings [data-state="sent"]')))).every(Boolean), 15000);
  console.log(`All ${phones.length} peers recorded locally and the host verified and acknowledged ${guests.length} guest videos.`);
}

async function verifyAndroidHost(phone) {
  const state = await phone.evaluate(() => ({
    secure: isSecureContext,
    background: getComputedStyle(document.body).backgroundColor,
  }));
  assert(state.secure, "Room needs a secure WebView origin");
  assert.match(state.background, /^rgb\(0, 0, 0\)$/);
  await startHostedRoom(phone, "Android smoke host");
  try {
    await until("embedded Android room host", () => phone.evaluate(() =>
      /castroom-v[234]-/.test(document.querySelector("#invite-value")?.textContent || '')));
  } catch (error) {
    const status = await phone.evaluate(() => document.querySelector('#room-status')?.textContent);
    throw new Error(`${error.message}. App status was “${status}”.`, { cause: error });
  }
  await phone.click("#camera-toggle");
  await until("Android camera preview", () => phone.evaluate(() =>
    document.querySelector("#local-preview")?.srcObject?.getVideoTracks()
      .some((track) => track.enabled && track.readyState === "live")), 35000);
  await phone.click("#take-control");
  await until("Android camera recording", () => phone.state('#local-camera-card[data-state="recording"]'));
  await delay(2500);
  await phone.click("#take-control");
  await until("video saved on the Android host", () => phone.state('#local-recordings [data-state="ready"]'));
  await phone.click('#local-recordings [data-state="ready"] button');
  await until("Android Downloads export", () => phone.state('#local-recordings [data-state="exported"]'));
  console.log("Android hosted a private room, recorded video, and exported it to Downloads.");
}

const connections = [];

async function start(serial) {
  if (process.env.CASTCORDER_QA_ALREADY_INSTALLED !== "1") {
    adb(serial, "install", "--no-incremental", "-r", apk);
  }
  if (!syntheticCameras) {
    adb(serial, "shell", "pm", "grant", appId, "android.permission.CAMERA");
    adb(serial, "shell", "pm", "grant", appId, "android.permission.RECORD_AUDIO");
  }
  adb(serial, "shell", "am", "start", "-n", `${appId}/.MainActivity`);
  const pid = await until("Android app process", () => {
    try {
      const processId = adb(serial, "shell", "pidof", appId);
      return /^\d+$/.test(processId) && processId;
    } catch {
      return false;
    }
  });
  const port = adb(serial, "forward", "tcp:0", `localabstract:webview_devtools_remote_${pid}`);
  assert.match(port, /^[0-9]+$/);
  const connection = { serial, port };
  connections.push(connection);
  const page = await until("app-owned WebView", async () => {
    try {
      const response = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(2000) });
      return (await response.json()).find((target) => target.url.startsWith(appOrigin + "/assets/"));
    } catch {
      return false;
    }
  });
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  connection.socket = socket;
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", () => reject(new Error("Cannot connect to WebView")), { once: true });
  });
  const view = new WebPage(socket);
  await until("room controls", () => view.state("#participant-name"));
  await view.observePeers();
  if (syntheticCameras) {
    await view.evaluate(() => {
      navigator.mediaDevices.getUserMedia = async () => {
        const canvas = document.createElement('canvas');
        canvas.width = 640;
        canvas.height = 360;
        const context = canvas.getContext('2d');
        let frame = 0;
        function draw() {
          context.fillStyle = frame++ % 2 ? '#fbc942' : '#21c89f';
          context.fillRect(0, 0, 640, 360);
        }
        draw();
        const video = canvas.captureStream(20);
        const timer = setInterval(draw, 50);
        const audio = new AudioContext();
        await audio.resume();
        const output = audio.createMediaStreamDestination();
        const oscillator = audio.createOscillator();
        oscillator.connect(output);
        oscillator.start();
        window.addEventListener('pagehide', () => {
          clearInterval(timer);
          oscillator.stop();
          audio.close();
        }, { once: true });
        return new MediaStream([...video.getVideoTracks(), ...output.stream.getAudioTracks()]);
      };
    });
  }
  return view;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const serials = [hostSerial, ...guestSerials];
  if (!apk || !hostSerial || new Set(serials).size !== serials.length) {
    throw new Error("Pass the lab APK, one host serial, and optional distinct guest serials");
  }
  try {
    const host = await start(hostSerial);
    console.log('Host Android WebView is open.');
    const guests = [];
    for (const serial of guestSerials) {
      guests.push(await start(serial));
      console.log(`Guest ${guests.length} Android WebView is open.`);
    }
    if (guests.length) await verifyNearbyRoom(host, ...guests);
    else await verifyAndroidHost(host);
  } finally {
    for (const { serial, port, socket } of connections) {
      socket?.close();
      try {
        adb(serial, "forward", "--remove", `tcp:${port}`);
      } catch {
        // A disconnected test device drops its own forwards.
      }
    }
  }
}
