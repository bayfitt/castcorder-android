const key = 'castcorder.capture-settings.v1';
const $ = (id) => document.getElementById(id);
const defaultBitrates = [2000000, 4000000, 6000000, 8000000];
const codecNames = { h264: 'H.264 + AAC · MP4 (compatible)', hevc: 'HEVC + AAC · MP4', av1: 'AV1 + AAC · MP4' };
const codecPreference = ['h264', 'hevc', 'av1'];
const defaultCameras = [
  { id: 'front', label: 'Front camera', facing: 'front', zoomMin: 1, zoomMax: 1, exposureMin: 0, exposureMax: 0 },
  { id: 'back', label: 'Rear camera', facing: 'back', zoomMin: 1, zoomMax: 1, exposureMin: 0, exposureMax: 0 },
];
const settings = {
  dialog: $('camera-settings-dialog'), codec: $('recording-format'), bitrate: $('recording-bitrate'), fps: $('recording-fps'),
  camera: $('recording-camera'), mic: $('recording-mic'), zoom: $('recording-zoom'), exposure: $('recording-exposure'),
  estimate: $('recording-estimate'),
};
let preferences = {};
try { preferences = JSON.parse(localStorage.getItem(key) || '{}') || {}; } catch { /* Use device defaults. */ }
let capabilities;
let roomInputs = [];
let liveTrack;

function readCapabilities() {
  let native = {};
  try { native = JSON.parse(window.RoomNative?.getRecordingFormats?.() || '{}') || {}; } catch { /* Preview defaults. */ }
  const advertised = (native.videoCodecs || []).map((codec) => typeof codec === 'string' ? codec : codec.id);
  const codecs = codecPreference.filter((codec) => advertised.includes(codec));
  return {
    codecs: codecs.length ? codecs : ['h264'],
    bitrates: native.videoBitratesBps?.length ? native.videoBitratesBps : defaultBitrates,
    bitratesByCodec: native.videoBitratesByCodec || {},
    audioRate: native.audioBitrateBps || 96000,
    cameras: native.cameras?.length ? native.cameras : defaultCameras,
    microphones: native.microphones || [],
  };
}

const facingMode = (camera) => /back|rear|environment/i.test(String(camera?.facing || '')) ? 'environment' : 'user';

function currentCamera() {
  return capabilities.cameras.find(({ id }) => String(id) === String(preferences.cameraId)) ||
    capabilities.cameras.find((camera) => facingMode(camera) === 'user') || capabilities.cameras[0];
}

const normalizedMicLabel = (label) => String(label || '').trim().toLowerCase();

function matchMic(microphone) {
  const wanted = normalizedMicLabel(microphone?.webLabel || microphone?.label);
  if (!wanted) return undefined;
  const nativeMatches = capabilities.microphones.filter(({ webLabel, label }) =>
    normalizedMicLabel(webLabel || label) === wanted);
  const roomMatches = roomInputs.filter(({ label }) => normalizedMicLabel(label) === wanted);
  return nativeMatches.length === 1 && roomMatches.length === 1 ? roomMatches[0].deviceId : undefined;
}

function clamp(value, low, high, fallback) {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? Math.min(high, Math.max(low, parsed)) : fallback;
}

function bitratesFor(codec) {
  const values = capabilities.bitratesByCodec[codec];
  return Array.isArray(values) && values.length ? values : capabilities.bitrates;
}

function codecsFor(camera) {
  if (!camera?.fpsByCodec) return capabilities.codecs;
  const supported = capabilities.codecs.filter((codec) => camera.fpsByCodec[codec]?.length);
  return supported.length ? supported : capabilities.codecs;
}

function frameRatesFor(camera, codec) {
  return camera?.fpsByCodec?.[codec] || [];
}

export function recordingPreferences() {
  if (!capabilities) capabilities = readCapabilities();
  const camera = currentCamera();
  const mic = capabilities.microphones.find(({ id }) => String(id) === String(preferences.microphoneId));
  const codecs = codecsFor(camera);
  const videoCodec = codecs.includes(preferences.codec) ? preferences.codec : codecs[0];
  const frameRates = frameRatesFor(camera, videoCodec);
  const preferredFps = Number(preferences.fps) || 30;
  const fps = frameRates.length ? frameRates.reduce((nearest, rate) =>
    Math.abs(rate - preferredFps) < Math.abs(nearest - preferredFps) ? rate : nearest) : 0;
  const bitrate = Number(preferences.bitrateBps);
  const allowedBitrates = bitratesFor(videoCodec);
  const exposure = clamp(preferences.exposure, camera?.exposureMin || 0, camera?.exposureMax || 0, 0);
  return {
    codec: videoCodec,
    fps,
    bitrateBps: allowedBitrates.includes(bitrate) ? bitrate
      : allowedBitrates.includes(4000000) ? 4000000 : allowedBitrates[0],
    cameraId: camera ? String(camera.id) : '',
    microphoneId: mic ? Number(mic.id) : -1,
    facingMode: facingMode(camera),
    webMicId: preferences.microphoneId?.startsWith?.('web:') ? preferences.microphoneId.slice(4) : matchMic(mic),
    zoom: clamp(preferences.zoom, camera?.zoomMin || 1, camera?.zoomMax || 1, 1),
    exposure,
    exposureEv: exposure * (Number(camera?.exposureStep) || 0),
    audioBitrateBps: capabilities.audioRate,
  };
}

export async function applyRoomCameraSettings(track) {
  if (!track?.getCapabilities || !track.applyConstraints || track.readyState !== 'live') return;
  const available = track.getCapabilities();
  const prefs = recordingPreferences();
  const advanced = {};
  if (available.zoom && Number.isFinite(available.zoom.max)) {
    advanced.zoom = clamp(prefs.zoom, available.zoom.min, available.zoom.max, 1);
  }
  if (available.exposureCompensation && Number.isFinite(available.exposureCompensation.max)) {
    advanced.exposureCompensation = clamp(prefs.exposureEv,
      available.exposureCompensation.min, available.exposureCompensation.max, 0);
  }
  if (Object.keys(advanced).length) {
    await track.applyConstraints({ ...track.getConstraints?.(), advanced: [advanced] }).catch(() => {});
  }
}

async function scanInputs() {
  try {
    const inputs = (await navigator.mediaDevices?.enumerateDevices?.() || [])
      .filter((device) => device.kind === 'audioinput' && device.deviceId && device.label && device.deviceId !== 'default');
    roomInputs = [...new Map(inputs.map((device) => [device.deviceId, device])).values()];
  } catch { roomInputs = []; }
}

export function setActiveRoomCamera(track) {
  liveTrack = track;
  if (settings.dialog?.open) {
    void scanInputs().then(renderSettings);
  }
}

function fill(select, choices, value) {
  select.textContent = '';
  select.append(...choices.map(([id, label]) => new Option(label, id)));
  select.value = String(value);
}

function range(control, min, max, step, value, label) {
  const visible = Number.isFinite(min) && Number.isFinite(max) && max > min;
  $(`${control.id}-row`).hidden = !visible;
  if (!visible) return;
  control.min = min;
  control.max = max;
  control.step = step;
  control.value = value;
  $(`${control.id}-value`).textContent = label(Number(control.value));
}

function renderSettings() {
  if (!settings.dialog) return;
  const current = recordingPreferences();
  const camera = currentCamera();
  const micChoices = capabilities.microphones.map(({ id, label }) => [String(id), label]);
  const nativeRoomIds = new Set(capabilities.microphones
    .map((microphone) => matchMic(microphone))
    .filter(Boolean));
  const availableRoomInputs = roomInputs.filter(({ deviceId }) => !nativeRoomIds.has(deviceId));
  const roomLabelCounts = new Map();
  for (const { label } of availableRoomInputs) {
    const normalized = normalizedMicLabel(label);
    roomLabelCounts.set(normalized, (roomLabelCounts.get(normalized) || 0) + 1);
  }
  const roomLabelIndices = new Map();
  for (const mic of availableRoomInputs) {
    const normalized = normalizedMicLabel(mic.label);
    const index = (roomLabelIndices.get(normalized) || 0) + 1;
    roomLabelIndices.set(normalized, index);
    const collidesWithNative = capabilities.microphones.some(({ webLabel, label }) =>
      normalizedMicLabel(webLabel || label) === normalized);
    const suffix = roomLabelCounts.get(normalized) > 1 || collidesWithNative
      ? ` · room input ${index}` : ' · rooms';
    micChoices.push([`web:${mic.deviceId}`, `${mic.label}${suffix}`]);
  }
  fill(settings.codec, codecsFor(camera).map((codec) => [codec, codecNames[codec]]), current.codec);
  const rates = frameRatesFor(camera, current.codec);
  fill(settings.fps, rates.length ? rates.map((rate) => [rate, `${rate} FPS`]) : [[0, 'Automatic']], current.fps);
  fill(settings.bitrate, bitratesFor(current.codec).map((rate) => [rate, `${rate / 1000000} Mbps`]), current.bitrateBps);
  fill(settings.camera, capabilities.cameras.map(({ id, label }) => [id, label]), current.cameraId);
  fill(settings.mic, [['-1','System default'], ...micChoices], preferences.microphoneId || '-1');
  if (!settings.mic.value) settings.mic.value = '-1';
  const hourlyGb = (current.bitrateBps + current.audioBitrateBps) * 3600 / 8000000000;
  settings.estimate.textContent = `${current.bitrateBps / 1000000} Mbps video and ${current.audioBitrateBps / 1000} kbps audio · about ${hourlyGb.toFixed(2)} GB per hour`;
  range(settings.zoom, camera?.zoomMin, camera?.zoomMax, 0.1, current.zoom, (n) => `${n.toFixed(1)}×`);
  range(settings.exposure, camera?.exposureMin, camera?.exposureMax, 1, current.exposure,
    (n) => `${(n * (camera?.exposureStep || 0)).toFixed(1)} EV`);
}

function applySettings(updateLive = false) {
  try { localStorage.setItem(key, JSON.stringify(preferences)); } catch { /* Session use still works. */ }
  renderSettings();
  if (!updateLive) return;
  const current = recordingPreferences();
  if (liveTrack) void applyRoomCameraSettings(liveTrack);
  window.RoomNative?.adjustNativeControls?.(current.zoom, current.exposure);
}

export function initializeCaptureSettings({ isRecording, onInputsChanged }) {
  if (!settings.dialog) return;
  const generalSettings = $('settings-dialog');
  let originalInputs;
  let fromGeneralSettings = false;
  const captureInputs = () => {
    const current = recordingPreferences();
    return JSON.stringify([current.cameraId, current.webMicId, current.fps]);
  };
  const openCameraSettings = () => {
    capabilities = readCapabilities();
    renderSettings();
    originalInputs = captureInputs();
    $('camera-settings-note').hidden = !isRecording();
    settings.dialog.showModal();
    void scanInputs().then(renderSettings);
  };
  $('open-camera-settings').addEventListener('click', openCameraSettings);
  $('open-settings').addEventListener('click', () => generalSettings.showModal());
  $('close-settings').addEventListener('click', () => generalSettings.close());
  $('show-camera-settings').addEventListener('click', () => {
    fromGeneralSettings = true;
    generalSettings.close();
    openCameraSettings();
  });
  $('close-camera-settings').addEventListener('click', () => settings.dialog.close());
  settings.dialog.addEventListener('close', () => {
    if (originalInputs !== captureInputs()) onInputsChanged();
    if (fromGeneralSettings) {
      fromGeneralSettings = false;
      generalSettings.showModal();
      $('show-camera-settings').focus();
    }
  });
  settings.codec.addEventListener('change', () => { preferences.codec = settings.codec.value; applySettings(); });
  settings.fps.addEventListener('change', () => { preferences.fps = Number(settings.fps.value); applySettings(); });
  settings.bitrate.addEventListener('change', () => { preferences.bitrateBps = settings.bitrate.value; applySettings(); });
  settings.camera.addEventListener('change', () => {
    Object.assign(preferences, { cameraId: settings.camera.value, zoom: 1, exposure: 0 });
    applySettings();
  });
  settings.mic.addEventListener('change', () => { preferences.microphoneId = settings.mic.value; applySettings(); });
  settings.zoom.addEventListener('input', () => { preferences.zoom = settings.zoom.value; applySettings(true); });
  settings.exposure.addEventListener('input', () => { preferences.exposure = settings.exposure.value; applySettings(true); });
}
