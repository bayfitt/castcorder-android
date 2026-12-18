import { spawn, execFileSync } from "node:child_process";
import { createServer } from "node:http";
import { once } from "node:events";
import { networkInterfaces, tmpdir } from "node:os";
import { mkdtemp, readFile, mkdir, writeFile, rm } from "node:fs/promises";
import { join, resolve, sep, basename, extname } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { until, WebPage, verifyNearbyRoom } from "../android/nearby-room.mjs";

const runner = process.argv[2];
if (!runner) throw new Error("Pass the native control stdio runner");
const roles = ["host", "guest", "guest2"];
const chrome = process.env.CHROME || "google-chrome";
const assets = fileURLToPath(new URL("../../app/src/main/assets/", import.meta.url));
const lan = Object.values(networkInterfaces()).flat().find((address) =>
  address.address === process.env.CASTCORDER_QA_LAN_IP && address.family === "IPv4");
if (!lan || !lan.cidr) throw new Error("Set CASTCORDER_QA_LAN_IP to a private IPv4 address of this machine");
const prefix = Number(lan.cidr.split("/").pop());
const scratch = await mkdtemp(join(tmpdir(), "castcorder-browser-"));
const processes = [];
const nativePeers = new Map();
const connections = [];
const exports = new Map();
const exportedFiles = [];

function openController(role) {
  const child = spawn(runner, [], { stdio: ["pipe", "pipe", "inherit"] });
  processes.push(child);
  nativePeers.set(role, child);
  const waiting = [];
  const output = createInterface({ input: child.stdout });
  output.on("line", (line) => {
    const request = waiting.shift();
    if (request) {
      clearTimeout(request.timeout);
      try {
        request.resolve(JSON.parse(line));
      } catch (error) {
        request.reject(error);
      }
    }
  });
  child.on("exit", () => {
    for (const request of waiting.splice(0)) {
      clearTimeout(request.timeout);
      request.reject(new Error("Castcorder native control runner stopped"));
    }
  });
  return (message) => new Promise((resolveRequest, rejectRequest) => {
    const timeout = setTimeout(() => rejectRequest(new Error("Castcorder native call timed out")), 15000);
    waiting.push({ resolve: resolveRequest, reject: rejectRequest, timeout });
    child.stdin.write(JSON.stringify(message) + "\n");
  });
}

const control = Object.fromEntries(roles.map((role) => [role, openController(role)]));

const bridgeCode = `
  const role = location.pathname.split('/')[1];
  function send(route, value) {
    const call = new XMLHttpRequest();
    call.open('POST', '/' + role + '/' + route, false);
    call.setRequestHeader('content-type', 'application/json');
    call.send(JSON.stringify(value));
    if (call.status !== 200) throw new Error('Native bridge unavailable');
    return JSON.parse(call.responseText);
  }
  window.RoomNative = {
    call(value) { return JSON.stringify(send('control', JSON.parse(value))); },
    beginExport(name, mime) { return send('export', { action: 'begin', name, mime }); },
    writeExport(id, base64) { return send('export', { action: 'write', id, base64 }); },
    finishExport(id) { return send('export', { action: 'finish', id }); },
    abortExport(id) { return send('export', { action: 'abort', id }); },
  };
`;

async function route(request, response) {
  const url = new URL(request.url, "http://127.0.0.1");
  const [, role, kind, ...segments] = url.pathname.split("/");
  if (!Object.hasOwn(control, role)) throw new Error("Unknown fixture peer");
  if (kind === "control" || kind === "export") {
    let body = "";
    for await (const part of request) {
      body += part;
      if (body.length > 1024 * 1024) throw new Error("Fixture request too large");
    }
    const message = JSON.parse(body);
    let result;
    if (kind === "control") {
      if (message.op === "host") Object.assign(message, { ip: lan.address, prefix });
      result = await control[role](message);
    } else if (message.action === "begin") {
      const id = `${role}-${exports.size}`;
      exports.set(id, { name: basename(message.name), parts: [] });
      result = id;
    } else {
      const record = exports.get(message.id);
      if (!record) throw new Error("Invalid test export");
      if (message.action === "write") record.parts.push(Buffer.from(message.base64, "base64"));
      if (message.action === "finish") {
        const path = join(scratch, `received-${record.name}`);
        await writeFile(path, Buffer.concat(record.parts));
        exportedFiles.push(path);
      }
      if (message.action !== "write") exports.delete(message.id);
      result = true;
    }
    response.writeHead(200, { "content-type": "application/json" });
    response.end(JSON.stringify(result));
    return;
  }
  if (kind === "fixture.js") {
    response.writeHead(200, { "content-type": "text/javascript" });
    response.end(bridgeCode);
    return;
  }
  if (kind !== "assets") throw new Error("Unknown fixture asset");
  const asset = resolve(assets, ...segments);
  if (!asset.startsWith(resolve(assets) + sep)) throw new Error("Asset is outside the fixture");
  const mimes = { ".html": "text/html", ".mjs": "text/javascript", ".css": "text/css", ".png": "image/png", ".webp": "image/webp" };
  let content = await readFile(asset);
  if (basename(asset) === "index.html") {
    content = content.toString()
      .replace(/connect-src 'none'/g, "connect-src 'self'")
      .replace("<head>", '<head><script src="../fixture.js"></script>');
  }
  response.writeHead(200, { "content-type": mimes[extname(asset)] || "application/octet-stream" });
  response.end(content);
}

const server = createServer((request, response) => {
  route(request, response).catch(() => {
    response.writeHead(400);
    response.end("Fixture request failed");
  });
});
server.listen(0, "127.0.0.1");
await once(server, "listening");

async function start(role) {
  const profile = join(scratch, role);
  await mkdir(profile);
  const child = spawn(chrome, [
    "--headless", "--no-first-run", "--disable-background-networking", "--disable-component-update",
    "--disable-dev-shm-usage", "--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream",
    "--disable-features=WebRtcHideLocalIpsWithMdns", "--autoplay-policy=no-user-gesture-required",
    "--remote-debugging-port=0", `--user-data-dir=${profile}`, "about:blank",
  ], {
    stdio: "ignore",
    env: { ...process.env, TMPDIR: process.env.CASTCORDER_QA_CHROME_TMP || "/tmp" },
  });
  processes.push(child);
  const debugging = await until("fixture Chrome DevTools", () => readFile(join(profile, "DevToolsActivePort"), "utf8").catch(() => false));
  const port = Number(debugging.split("\n")[0]);
  const tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const socket = new WebSocket(tabs.find((tab) => tab.type === "page").webSocketDebuggerUrl);
  connections.push(socket);
  await until("fixture Chrome connection", () => socket.readyState === WebSocket.OPEN);
  const page = new WebPage(socket);
  await page.request("Emulation.setDeviceMetricsOverride", {
    width: 393, height: 852, deviceScaleFactor: 2, mobile: true,
  });
  await page.request("Page.navigate", {
    url: `http://127.0.0.1:${server.address().port}/${role}/assets/index.html`,
  });
  await until("fixture room controls", () => page.state("#participant-name"));
  await page.observePeers();
  return page;
}

try {
  const [host, ...guests] = await Promise.all(roles.map(start));
  await until("Deep purple theme and camera mark", () => host.evaluate(() => {
    const mark = document.querySelector('.brand-mark img');
    return getComputedStyle(document.body).backgroundColor === 'rgb(5, 1, 9)' && mark?.naturalWidth > 0;
  }));
  if (process.env.CASTCORDER_QA_PREVIEW) {
    const { data } = await host.request("Page.captureScreenshot", { format: "png" });
    await writeFile(process.env.CASTCORDER_QA_PREVIEW, Buffer.from(data, "base64"));
  }
  await verifyNearbyRoom(host, ...guests);
  for (const [index] of guests.entries()) {
    await host.click('#received-recordings [data-state="verified"] button');
    const exported = await until("host video export", () => exportedFiles[index]);
    await until("host marks saved recording", async () => await host.evaluate(() =>
      document.querySelectorAll('#received-recordings [data-state="exported"]').length) === index + 1);
    execFileSync("ffmpeg", [
      "-v", "error", "-xerror", "-i", exported, "-map", "0:v:0", "-map", "0:a:0", "-f", "null", "-",
    ], { timeout: 15000 });
  }
  console.log(`The host exported ${exportedFiles.length} guest recordings that decoded with both audio and video.`);
  const hostId = await host.evaluate(() => JSON.parse(window.RoomNative.call(JSON.stringify({op: 'poll'}))).hostId);
  const guestFlow = () => Promise.all(guests.map((guest) => guest.evaluate(async (id) => {
    const status = JSON.parse(window.RoomNative.call(JSON.stringify({op: 'media_status'})));
    const route = status.links.find(({peer}) => peer !== id);
    const pc = window.testPeers.find(({peerId}) => peerId === route?.peer);
    if (!route?.ready || !pc) return null;
    const stats = await pc.getStats();
    const stream = [...stats.values()].find((row) => row.type === 'inbound-rtp' && row.kind === 'video');
    return { packets: route.received, frames: stream?.framesDecoded || 0 };
  }, hostId)));
  const before = await guestFlow();
  if (!before.every((sample) => sample?.frames > 0)) throw new Error('Guest-to-guest live video is missing');
  const coordinator = nativePeers.get('host');
  const stopped = once(coordinator, 'exit');
  coordinator.kill();
  await stopped;
  await delay(23000);
  const afterPresence = await guestFlow();
  if (!afterPresence.every((sample, index) => sample && sample.frames > before[index].frames)) {
    throw new Error('Guest video did not survive the room presence interval');
  }
  await until('guest-to-guest video after stopping the coordinator', async () => (await guestFlow()).every((sample, index) =>
    sample && sample.frames > afterPresence[index].frames + 3 && sample.packets > afterPresence[index].packets + 3), 6000);
  console.log('Both guests kept receiving live video and WireGuard packets after the host exited and the old presence interval passed.');
} finally {
  for (const socket of connections) socket.close();
  for (const process of processes) process.kill();
  server.closeAllConnections();
  server.close();
  await rm(scratch, { recursive: true, force: true, maxRetries: 5 }).catch(() => {});
}
