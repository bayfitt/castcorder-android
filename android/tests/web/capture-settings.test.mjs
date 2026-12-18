// SPDX-License-Identifier: 0BSD

import test from 'node:test';
import assert from 'node:assert/strict';

class MockElement {
  constructor(id) {
    this.id = id;
    this.value = '';
    this.hidden = false;
    this.open = false;
    this.children = [];
    this.listeners = new Map();
  }

  addEventListener(type, listener) {
    const listeners = this.listeners.get(type) || [];
    listeners.push(listener);
    this.listeners.set(type, listeners);
  }

  dispatch(type) {
    for (const listener of this.listeners.get(type) || []) listener({ currentTarget: this });
  }

  set textContent(text) {
    this.children = [];
    this.text = text;
  }

  get textContent() { return this.text || ''; }

  append(...children) {
    this.children.push(...children);
    if (!children.some((child) => child.value === this.value)) this.value = children[0]?.value || '';
  }

  showModal() { this.open = true; }
  close() { this.open = false; this.dispatch('close'); }
  focus() {}
}

const elements = new Map();
globalThis.document = {
  getElementById(id) {
    if (!elements.has(id)) elements.set(id, new MockElement(id));
    return elements.get(id);
  },
};
globalThis.Option = class MockOption {
  constructor(text, value) {
    this.text = text;
    this.value = String(value);
  }
};
const stored = new Map();
globalThis.localStorage = {
  getItem: (key) => stored.get(key) || null,
  setItem: (key, value) => stored.set(key, value),
};

const camera = (id, label, facing) => ({
  id, label, facing, zoomMin: 1, zoomMax: 3, exposureMin: -2, exposureMax: 2, exposureStep: 0.5,
  fpsByCodec: { h264: [30], hevc: [24, 30] },
});
const makeCapabilities = (microphones) => ({
  videoCodecs: ['h264', 'hevc'],
  videoBitratesBps: [2_000_000, 4_000_000],
  videoBitratesByCodec: { h264: [2_000_000, 4_000_000], hevc: [2_000_000, 4_000_000] },
  audioBitrateBps: 96_000,
  cameras: [camera('front', 'Front camera', 'front'), camera('back', 'Rear camera', 'rear')],
  microphones,
});

let browserInputs = [];
let capabilities = makeCapabilities([
  { id: 101, label: 'NE2217 · Built-in microphone · input 101', webLabel: 'NE2217' },
  { id: 102, label: 'NE2217 · Built-in microphone · input 102', webLabel: 'NE2217' },
]);
globalThis.window = {
  RoomNative: { getRecordingFormats: () => JSON.stringify(capabilities), adjustNativeControls() {} },
};
Object.defineProperty(globalThis, 'navigator', {
  configurable: true,
  value: { mediaDevices: { enumerateDevices: async () => browserInputs } },
});

const { initializeCaptureSettings, recordingPreferences } = await import('../../app/src/main/assets/capture-settings.mjs');

test('microphone picker keeps Android IDs, exposes ambiguous room inputs, and retains unique routing', async () => {
  browserInputs = [
    { kind: 'audioinput', deviceId: 'default', label: 'NE2217' },
    { kind: 'audioinput', deviceId: 'room-1', label: 'NE2217' },
    { kind: 'audioinput', deviceId: 'room-2', label: 'NE2217' },
  ];
  initializeCaptureSettings({ isRecording: () => false, onInputsChanged() {} });
  document.getElementById('open-camera-settings').dispatch('click');
  await new Promise((resolve) => setImmediate(resolve));

  const micSelect = document.getElementById('recording-mic');
  const labels = () => micSelect.children.map(({ text }) => text);
  assert.deepEqual(labels(), [
    'System default',
    'NE2217 · Built-in microphone · input 101',
    'NE2217 · Built-in microphone · input 102',
    'NE2217 · room input 1',
    'NE2217 · room input 2',
  ]);

  micSelect.value = '102';
  micSelect.dispatch('change');
  assert.equal(recordingPreferences().microphoneId, 102);
  assert.equal(recordingPreferences().webMicId, undefined, 'ambiguous labels must not choose the first room route');

  micSelect.value = 'web:room-2';
  micSelect.dispatch('change');
  assert.equal(recordingPreferences().microphoneId, -1);
  assert.equal(recordingPreferences().webMicId, 'room-2');

  const formatSelect = document.getElementById('recording-format');
  assert.deepEqual(formatSelect.children.map(({ value }) => value), ['h264', 'hevc']);
  assert.equal(recordingPreferences().codec, 'h264');
  formatSelect.value = 'hevc';
  formatSelect.dispatch('change');
  const fpsSelect = document.getElementById('recording-fps');
  assert.deepEqual(fpsSelect.children.map(({ value }) => value), ['24', '30']);
  fpsSelect.value = '24';
  fpsSelect.dispatch('change');
  const bitrateSelect = document.getElementById('recording-bitrate');
  bitrateSelect.value = '2000000';
  bitrateSelect.dispatch('change');
  const cameraSelect = document.getElementById('recording-camera');
  assert.deepEqual(cameraSelect.children.map(({ value }) => value), ['front', 'back']);
  cameraSelect.value = 'back';
  cameraSelect.dispatch('change');
  assert.equal(recordingPreferences().cameraId, 'back');
  assert.equal(recordingPreferences().codec, 'hevc');
  assert.equal(recordingPreferences().fps, 24);
  assert.equal(recordingPreferences().bitrateBps, 2_000_000);

  browserInputs = [{ kind: 'audioinput', deviceId: 'room-single', label: 'Conference mic' }];
  capabilities = makeCapabilities([
    { id: 7, label: 'Conference mic · Built-in microphone', webLabel: 'Conference mic' },
  ]);
  document.getElementById('camera-settings-dialog').close();
  document.getElementById('open-camera-settings').dispatch('click');
  await new Promise((resolve) => setImmediate(resolve));
  micSelect.value = '7';
  micSelect.dispatch('change');
  assert.equal(recordingPreferences().microphoneId, 7);
  assert.equal(recordingPreferences().webMicId, 'room-single');
});
