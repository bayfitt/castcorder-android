import { formatBytes, makeMediaHostCandidate, safeFileName, safeVideoFileName, safeVideoMime, sanitizeDescription, Sha256 } from './core.mjs';
import { applyRoomCameraSettings, initializeCaptureSettings, recordingPreferences, setActiveRoomCamera } from './capture-settings.mjs';
import { actionLabel, initializeActionLabels } from './control-labels.mjs';
import { initializeAppUpdates } from './app-updates.mjs';

const $ = (id) => document.getElementById(id);
const el = {
  status: $('room-status'), connection: $('connection-pill'), name: $('participant-name'), inviteInput: $('invite-code'),
  host: $('host-room'), join: $('join-room'), camera: $('camera-toggle'), copy: $('copy-invite'), inviteBox: $('room-invite'),
  leave: $('leave-room'), inviteValue: $('invite-value'), inviteLabel: $('invite-label'),
  roomModeOnline: $('room-mode-online'), roomModeNearby: $('room-mode-nearby'), roomModeNote: $('room-mode-note'),
  roomProfileForm: $('room-profile-form'), roomProfileName: $('room-profile-name'), roomProfileAdd: $('add-room-profile'),
  roomProfileSelect: $('room-profile-select'),
  roomProfileList: $('room-profile-list'), roomProfileCount: $('room-profile-count'), roomProfileNote: $('room-profile-note'),
  roomProfileStatus: $('room-profile-status'),
  participants: $('participants'), peerCount: $('peer-count'), grid: $('video-grid'),
  localPreview: $('local-preview'), nativePreview: $('native-preview'), localCard: $('local-camera-card'), localCameraLabel: $('local-camera-label'),
  take: $('take-control'), takeLabel: $('take-control-label'), takeState: $('take-state'), takeDetail: $('take-detail'), localFiles: $('local-recordings'),
  audioTake: $('audio-control'), audioTakeLabel: $('audio-control-label'),
  localFileCount: $('local-file-count'), receivedFiles: $('received-recordings'), receivedCount: $('received-file-count'), toast: $('toast'),
};

initializeActionLabels();

const DB_NAME = 'castcorder-nearby-v1';
const DB_VERSION = 2;
const CHUNK_SIZE = 64 * 1024;
const MAX_RECORDING_BYTES = 4 * 1024 * 1024 * 1024;
const MAX_SEEN_SIGNALS = 1200;
const dbPromise = openDb();
const state = {
  id: null, hostId: null, roomId: null, invite: '', roomReady: false, roomOnline: null, coordinatorOffline: false,
  hostSeenInRoster: false, hostOfflineNotice: false,
  pollBackoffMs: 750, roomRoster: new Set(), localStream: null, capturePending: false, captureCanceled: false,
  roomConnecting: false, takeChanging: false, recording: null, nativeSolo: null, nativeSoloKind: null, recordingStarting: false, finishedTakeId: null,
  takeId: null, takeStatus: 'idle', pollTimer: 0, polling: false, peers: new Map(), pcs: new Map(),
  remoteCards: new Map(), seenSignals: new Set(), localInterface: null, mediaLinks: new Map(), directPeers: new Set(),
  uploading: new Map(), receivers: new Map(),
  localRecordings: [], receivedTransfers: [], localDownloads: [], toastTimer: 0, uploadQueue: [], activeUpload: null,
  roomProfiles: [], roomProfilesReady: false, roomProfilesError: '', activeRoomProfileId: null,
  selectedRoomProfileId: null, roomProfileWritePending: false,
};

function openDb() {
  return new Promise((resolve, reject) => {
    if (!('indexedDB' in window)) return reject(new Error('This WebView does not support local video storage.'));
    const request = indexedDB.open(DB_NAME, DB_VERSION);
    let blocked = false;
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains('recordings')) db.createObjectStore('recordings', { keyPath: 'id' });
      if (!db.objectStoreNames.contains('recordingChunks')) {
        const store = db.createObjectStore('recordingChunks', { keyPath: 'key' });
        store.createIndex('recordingId', 'recordingId', { unique: false });
      }
      if (!db.objectStoreNames.contains('transfers')) db.createObjectStore('transfers', { keyPath: 'id' });
      if (!db.objectStoreNames.contains('transferChunks')) {
        const store = db.createObjectStore('transferChunks', { keyPath: 'key' });
        store.createIndex('fileId', 'fileId', { unique: false });
      }
      if (!db.objectStoreNames.contains('rooms')) db.createObjectStore('rooms', { keyPath: 'id' });
    };
    request.onsuccess = () => {
      if (blocked) { request.result.close(); return; }
      resolve(request.result);
    };
    request.onerror = () => reject(request.error || new Error('Could not open local video storage.'));
    request.onblocked = () => {
      blocked = true;
      reject(new Error('Room storage is busy. Close another Castcorder window and reopen this screen.'));
    };
  });
}

async function dbRequest(storeName, mode, makeRequest) {
  const db = await dbPromise;
  return new Promise((resolve, reject) => {
    const tx = db.transaction(storeName, mode);
    const request = makeRequest(tx.objectStore(storeName));
    tx.oncomplete = () => resolve(request.result);
    request.onerror = () => reject(request.error || new Error(`Storage request failed: ${storeName}`));
    tx.onabort = () => reject(tx.error || new Error(`Storage transaction aborted: ${storeName}`));
  });
}

const dbGet = (store, key) => dbRequest(store, 'readonly', (s) => s.get(key));
const dbAll = (store) => dbRequest(store, 'readonly', (s) => s.getAll());
const dbPut = (store, value) => dbRequest(store, 'readwrite', (s) => s.put(value));
const dbDelete = (store, key) => dbRequest(store, 'readwrite', (s) => s.delete(key));
const dbIndexAll = (store, index, key) => dbRequest(store, 'readonly', (s) => s.index(index).getAll(IDBKeyRange.only(key)));

async function iterateIndex(storeName, indexName, value, visitor) {
  const db = await dbPromise;
  return new Promise((resolve, reject) => {
    const tx = db.transaction(storeName, 'readonly');
    const request = tx.objectStore(storeName).index(indexName).openCursor(IDBKeyRange.only(value));
    request.onerror = () => reject(request.error || new Error(`Storage cursor failed: ${storeName}`));
    request.onsuccess = () => {
      const cursor = request.result;
      if (!cursor) { resolve(); return; }
      try { visitor(cursor.value); cursor.continue(); }
      catch (error) { reject(error); }
    };
    tx.onabort = () => reject(tx.error || new Error(`Storage cursor aborted: ${storeName}`));
  });
}

function setStatus(message, kind = 'idle') {
  el.status.textContent = message;
  el.status.dataset.state = kind;
}

function showToast(message) {
  el.toast.textContent = message;
  el.toast.classList.add('show');
  clearTimeout(state.toastTimer);
  state.toastTimer = setTimeout(() => el.toast.classList.remove('show'), 2600);
}

function setConnection(status, kind) {
  el.connection.textContent = status;
  el.connection.dataset.state = kind;
  el.connection.title = '';
  el.connection.setAttribute('aria-label', status);
}

function requestObject(request) {
  if (!window.RoomNative || typeof window.RoomNative.call !== 'function') {
    throw new Error('The Android room service is not available in this build.');
  }
  const raw = window.RoomNative.call(JSON.stringify(request));
  if (raw && typeof raw === 'object') return raw;
  try { return JSON.parse(String(raw)); }
  catch { throw new Error(`Room service returned an invalid response: ${String(raw).slice(0, 100)}`); }
}

function callRoom(request) {
  const response = requestObject(request);
  if (!response || response.ok !== true) throw new Error(response?.error || 'Room request failed.');
  return response;
}

const roomReplies = new Map();
let roomRequestId = 0;
const ROOM_CONTROL_TIMEOUT = 240000;
window.castcorderRoomReply = (id, text) => {
  const reply = roomReplies.get(id);
  if (!reply) return;
  roomReplies.delete(id);
  clearTimeout(reply.timeout);
  try {
    const response = JSON.parse(text);
    if (response?.ok !== true) throw new Error(response?.error || 'Room request failed.');
    reply.resolve(response);
  } catch (error) { reply.reject(error); }
};

async function callRoomAsync(request) {
  if (typeof window.RoomNative?.callAsync !== 'function') return callRoom(request);
  const id = String(++roomRequestId);
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => {
      roomReplies.delete(id);
      reject(new Error('The host phone did not answer in time.'));
    }, ROOM_CONTROL_TIMEOUT);
    roomReplies.set(id, { resolve, reject, timeout });
    if (!window.RoomNative.callAsync(id, JSON.stringify(request))) {
      clearTimeout(timeout);
      roomReplies.delete(id);
      reject(new Error('Room control is busy. Try again in a moment.'));
    }
  });
}

function exportResult(result, action) {
  const text = String(result ?? '');
  if (text.startsWith('ERROR:')) throw new Error(text.slice(6).trim() || `${action} failed.`);
  if (!text || text === 'OK' || text === 'true') return text;
  return text;
}

function cleanName() {
  const name = String(el.name.value || '').trim().replace(/[\x00-\x1f\x7f]/g, '').slice(0, 32);
  return name || 'Camera';
}

function cleanInvite(input) {
  let value = String(input || '').trim();
  try {
    if (/^https?:\/\//i.test(value) || value.includes('://')) {
      const url = new URL(value);
      value = url.searchParams.get('invite') || url.searchParams.get('code') || url.pathname.split('/').filter(Boolean).pop() || value;
    }
  } catch { /* plain invite codes are accepted as typed */ }
  return value.trim();
}

function rememberName() {
  try { localStorage.setItem('castcorder.name', cleanName()); } catch { /* storage is optional */ }
}

function cleanRoomProfileName(value) {
  return String(value || '').trim().replace(/[\u0000-\u001f\u007f]/g, '').slice(0, 48);
}

function roomProfileNameKey(value) {
  return cleanRoomProfileName(value).normalize('NFKC').toLocaleLowerCase();
}

function newRoomProfileId() {
  if (typeof crypto?.randomUUID === 'function') return crypto.randomUUID();
  const bytes = new Uint32Array(4);
  if (typeof crypto?.getRandomValues === 'function') crypto.getRandomValues(bytes);
  else for (let i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 0xffffffff);
  return `room-${Date.now().toString(36)}-${Array.from(bytes, (value) => value.toString(36)).join('')}`;
}

function roomSessionActive() {
  return state.roomReady || state.roomConnecting;
}

function canHostRoomProfile() {
  return !roomSessionActive() && !state.recording && !state.nativeSolo && !state.recordingStarting && !state.takeChanging && state.takeStatus !== 'recording';
}

function roomProfileDeleteBlocker() {
  if (state.recording || state.nativeSolo || state.recordingStarting || state.takeChanging || state.takeStatus === 'recording') {
    return 'Stop and finish the current recording or take first.';
  }
  if (state.activeUpload || state.uploadQueue.length || state.uploading.size || state.receivers.size) {
    return 'Wait for active room transfers to finish first.';
  }
  return '';
}

function canEditRoomProfiles() {
  return state.roomProfilesReady && !roomSessionActive() && !state.roomProfileWritePending && !roomProfileDeleteBlocker();
}

function setRoomProfileNote(message) {
  if (el.roomProfileNote.textContent !== message) el.roomProfileNote.textContent = message;
}

function updateRoomProfileControls() {
  if (!el.roomProfileForm) return;
  const active = roomSessionActive();
  const blocker = roomProfileDeleteBlocker();
  const canEdit = canEditRoomProfiles();
  el.roomProfileName.disabled = !canEdit;
  el.roomProfileAdd.disabled = !canEdit;
  el.roomProfileSelect.disabled = !canEdit || !state.roomProfiles.length;
  el.host.disabled = !state.roomProfilesReady || !state.selectedRoomProfileId || !canHostRoomProfile() || state.roomProfileWritePending;
  if (active && state.activeRoomProfileId && state.id === state.hostId) {
    setRoomProfileNote(blocker
      ? `${blocker} Then confirm Delete to leave and remove the saved room. Recordings stay on this phone.`
      : 'Delete will leave this hosted room, then remove its saved profile. Recordings stay on this phone.');
  } else {
    setRoomProfileNote(active
      ? 'Leave the active room before editing saved rooms. Existing recordings stay on this phone.'
      : blocker ? `${blocker} Room profile changes are paused until it finishes.`
        : 'Saved on this phone. Hosting a saved room creates a fresh invite.');
  }
  for (const button of el.roomProfileList.querySelectorAll('[data-room-action]')) {
    const action = button.dataset.roomAction;
    const hostedProfile = action === 'delete' && active && !state.roomConnecting && !state.roomProfileWritePending && state.id === state.hostId &&
      state.activeRoomProfileId === button.dataset.roomProfileId;
    button.disabled = action === 'delete' ? !canEdit && !hostedProfile : !canEdit;
  }
}

function renderRoomProfiles() {
  if (!el.roomProfileList) return;
  const profiles = [...state.roomProfiles].sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }));
  el.roomProfileCount.textContent = String(profiles.length);
  if (!profiles.some((profile) => profile.id === state.selectedRoomProfileId)) {
    state.selectedRoomProfileId = profiles[0]?.id || null;
  }
  el.roomProfileSelect.textContent = '';
  const choose = document.createElement('option');
  choose.value = '';
  choose.textContent = profiles.length ? 'Choose a saved room' : 'Add a room to host';
  el.roomProfileSelect.append(choose);
  for (const profile of profiles) {
    const option = document.createElement('option');
    option.value = profile.id;
    option.textContent = profile.name;
    el.roomProfileSelect.append(option);
  }
  el.roomProfileSelect.value = state.selectedRoomProfileId || '';
  el.roomProfileList.textContent = '';
  if (!state.roomProfilesReady) {
    const empty = document.createElement('p');
    empty.className = 'empty-copy';
    empty.textContent = state.roomProfilesError || 'Loading saved rooms…';
    el.roomProfileList.append(empty);
    updateRoomProfileControls();
    return;
  }
  if (!profiles.length) {
    const empty = document.createElement('p');
    empty.className = 'empty-copy';
    empty.textContent = 'Your saved rooms will appear here. Add a name to keep a room on this phone.';
    el.roomProfileList.append(empty);
  }
  for (const profile of profiles) {
    const row = document.createElement('article');
    row.className = 'room-profile';
    row.dataset.roomProfileId = profile.id;
    row.dataset.active = String(profile.id === state.activeRoomProfileId);
    const details = document.createElement('div');
    details.className = 'room-profile-details';
    const name = document.createElement('h3');
    name.className = 'room-profile-name';
    name.textContent = profile.name;
    details.append(name);
    if (profile.id === state.activeRoomProfileId) {
      const hint = document.createElement('p');
      hint.className = 'room-profile-hint';
      hint.textContent = 'Active in this session';
      details.append(hint);
    }
    const actions = document.createElement('div');
    actions.className = 'room-profile-actions';
    for (const [action, label, className] of [
      ['rename', 'Rename', 'button button-secondary'],
      ['delete', 'Delete', 'button room-profile-delete'],
    ]) {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = `${className} room-profile-action`;
      button.dataset.roomAction = action;
      button.dataset.icon = action === 'delete' ? 'delete' : 'edit';
      button.dataset.roomProfileId = profile.id;
      button.append(actionLabel(label));
      button.setAttribute('aria-label', `${label} room: ${profile.name}`);
      actions.append(button);
    }
    row.append(details, actions);
    el.roomProfileList.append(row);
  }
  updateRoomProfileControls();
}

async function loadRoomProfiles() {
  try {
    const records = await dbAll('rooms');
    state.roomProfiles = records.filter((record) => record && typeof record.id === 'string' && cleanRoomProfileName(record.name))
      .map((record) => ({ ...record, name: cleanRoomProfileName(record.name) }));
    state.roomProfilesReady = true;
    state.roomProfilesError = '';
    el.roomProfileStatus.textContent = '';
    renderRoomProfiles();
  } catch (error) {
    state.roomProfilesReady = false;
    state.roomProfilesError = `Saved rooms could not be loaded: ${error.message}`;
    el.roomProfileStatus.textContent = state.roomProfilesError;
    renderRoomProfiles();
    setStatus(state.roomProfilesError, 'error');
  }
}

function reportRoomProfileError(action, error, status = el.roomProfileStatus) {
  const message = `${action}: ${error.message || error}`;
  status.textContent = message;
  setStatus(message, 'error');
  showToast(message);
}

function setRoomProfileWritePending(pending) {
  state.roomProfileWritePending = pending;
  updateRoomProfileControls();
  for (const id of ['rename-room-name', 'save-rename-room', 'cancel-rename-room', 'confirm-delete-room', 'cancel-delete-room']) {
    const control = $(id);
    if (control) control.disabled = pending;
  }
}

function uniqueRoomProfileName(name, exceptId = null) {
  const key = roomProfileNameKey(name);
  return !state.roomProfiles.some((profile) => profile.id !== exceptId && roomProfileNameKey(profile.name) === key);
}

async function addRoomProfile(event) {
  event.preventDefault();
  if (!canEditRoomProfiles()) return;
  const name = cleanRoomProfileName(el.roomProfileName.value);
  if (!name) {
    el.roomProfileStatus.textContent = 'Enter a room name first.';
    el.roomProfileName.focus();
    return;
  }
  if (!uniqueRoomProfileName(name)) {
    el.roomProfileStatus.textContent = 'A saved room already uses that name.';
    el.roomProfileName.focus();
    return;
  }
  const now = Date.now();
  const profile = { id: newRoomProfileId(), name, createdAt: now, updatedAt: now };
  setRoomProfileWritePending(true);
  try {
    await dbPut('rooms', profile);
    state.roomProfiles.push(profile);
    state.selectedRoomProfileId = profile.id;
    el.roomProfileName.value = '';
    el.roomProfileStatus.textContent = '';
    renderRoomProfiles();
    showToast(`Saved “${name}”.`);
  } catch (error) { reportRoomProfileError('Could not save room', error); }
  finally { setRoomProfileWritePending(false); }
}

let roomProfileForRename = null;
let roomProfileForDelete = null;

function openRoomProfileRename(profile) {
  if (!profile || !canEditRoomProfiles()) return;
  roomProfileForRename = profile.id;
  const input = $('rename-room-name');
  input.value = profile.name;
  $('rename-room-status').textContent = '';
  $('rename-room-description').textContent = `Choose a new name for “${profile.name}”.`;
  $('rename-room-dialog').showModal();
  input.focus();
  input.select();
}

async function saveRoomProfileRename(event) {
  event.preventDefault();
  const id = roomProfileForRename;
  if (!id || !canEditRoomProfiles()) return;
  const profile = state.roomProfiles.find((entry) => entry.id === id);
  if (!profile) return;
  const name = cleanRoomProfileName($('rename-room-name').value);
  if (!name) {
    $('rename-room-status').textContent = 'Enter a room name first.';
    $('rename-room-name').focus();
    return;
  }
  if (!uniqueRoomProfileName(name, id)) {
    $('rename-room-status').textContent = 'A saved room already uses that name.';
    $('rename-room-name').focus();
    return;
  }
  setRoomProfileWritePending(true);
  try {
    const updated = { ...profile, name, updatedAt: Date.now() };
    await dbPut('rooms', updated);
    state.roomProfiles = state.roomProfiles.map((entry) => entry.id === id ? updated : entry);
    $('rename-room-dialog').close();
    $('rename-room-status').textContent = '';
    renderRoomProfiles();
    showToast('Room renamed.');
  } catch (error) { reportRoomProfileError('Could not rename room', error, $('rename-room-status')); }
  finally { setRoomProfileWritePending(false); }
}

function openRoomProfileDelete(profile) {
  if (!profile) return;
  const hostedProfile = state.roomReady && !state.roomConnecting && state.id === state.hostId && state.activeRoomProfileId === profile.id;
  if (roomSessionActive() && !hostedProfile) return;
  roomProfileForDelete = profile.id;
  $('delete-room-status').textContent = '';
  $('delete-room-description').textContent = hostedProfile
    ? `Confirming will leave “${profile.name}” and remove its saved profile. Finish any recording or room transfer first. Existing recordings stay on this phone.`
    : `“${profile.name}” will be removed from saved rooms. Recordings already stored on this phone will stay untouched.`;
  $('delete-room-dialog').showModal();
}

async function deleteRoomProfile() {
  const id = roomProfileForDelete;
  if (!id || state.roomProfileWritePending) return;
  const profile = state.roomProfiles.find((entry) => entry.id === id);
  if (!profile) return;
  const hostedProfile = state.roomReady && !state.roomConnecting && state.id === state.hostId && state.activeRoomProfileId === id;
  if (roomSessionActive() && !hostedProfile) {
    $('delete-room-status').textContent = 'Leave the active room before deleting this saved room.';
    return;
  }
  $('delete-room-status').textContent = '';
  const blocker = roomProfileDeleteBlocker();
  if (blocker) {
    $('delete-room-status').textContent = blocker;
    return;
  }
  setRoomProfileWritePending(true);
  try {
    if (hostedProfile) {
      await leaveRoom();
      if (state.roomReady || state.roomConnecting) throw new Error('The active room did not finish closing. Try again after it is idle.');
    }
    await dbDelete('rooms', id);
    if (await dbGet('rooms', id)) throw new Error('The saved room is still present in local storage.');
    state.roomProfiles = state.roomProfiles.filter((entry) => entry.id !== id);
    if (state.selectedRoomProfileId === id) state.selectedRoomProfileId = null;
    $('delete-room-dialog').close();
    el.roomProfileStatus.textContent = '';
    renderRoomProfiles();
    showToast(`Deleted “${profile.name}”. Recordings were kept.`);
  } catch (error) { reportRoomProfileError('Could not delete room', error, $('delete-room-status')); }
  finally { setRoomProfileWritePending(false); }
}

function initializeRoomProfiles() {
  el.roomProfileForm.addEventListener('submit', addRoomProfile);
  el.roomProfileName.addEventListener('input', () => { el.roomProfileStatus.textContent = ''; });
  el.roomProfileSelect.addEventListener('change', () => {
    state.selectedRoomProfileId = el.roomProfileSelect.value || null;
    updateRoomProfileControls();
  });
  el.roomProfileList.addEventListener('click', (event) => {
    const button = event.target.closest('button[data-room-action]');
    if (!button || button.disabled) return;
    const profile = state.roomProfiles.find((entry) => entry.id === button.dataset.roomProfileId);
    if (!profile) return;
    if (button.dataset.roomAction === 'rename') openRoomProfileRename(profile);
    else if (button.dataset.roomAction === 'delete') openRoomProfileDelete(profile);
  });
  const renameDialog = $('rename-room-dialog');
  $('rename-room-form').addEventListener('submit', saveRoomProfileRename);
  $('cancel-rename-room').addEventListener('click', () => renameDialog.close());
  renameDialog.addEventListener('close', () => { roomProfileForRename = null; $('rename-room-status').textContent = ''; });
  $('rename-room-name').addEventListener('input', () => { $('rename-room-status').textContent = ''; });
  const deleteDialog = $('delete-room-dialog');
  $('cancel-delete-room').addEventListener('click', () => deleteDialog.close());
  $('confirm-delete-room').addEventListener('click', () => void deleteRoomProfile());
  deleteDialog.addEventListener('close', () => { roomProfileForDelete = null; $('delete-room-status').textContent = ''; });
  void loadRoomProfiles();
}

function addInterfaceHint(snapshot) {
  state.localInterface = snapshot.localInterface || state.localInterface;
  let hint = document.getElementById('local-interface-note');
  if (!hint && state.localInterface) {
    hint = document.createElement('p');
    hint.id = 'local-interface-note';
    hint.className = 'file-meta';
    el.inviteBox.insertAdjacentElement('afterend', hint);
  }
  if (hint && state.localInterface?.ipv4) {
    hint.textContent = `Room listening on ${state.localInterface.ipv4}${state.localInterface.prefix ? `/${state.localInterface.prefix}` : ''}`;
  }
}

function updateRoomModeNote() {
  if (!el.roomModeNote) return;
  el.roomModeOnline.closest('.mode-option')?.classList.toggle('selected', el.roomModeOnline.checked);
  el.roomModeNearby.closest('.mode-option')?.classList.toggle('selected', el.roomModeNearby.checked);
  const online = state.roomReady ? state.roomOnline === true : el.roomModeOnline.checked;
  if (state.roomReady) {
    el.roomModeNote.textContent = online
      ? 'This phone hosts the room. DERP, Nostr, or Tor can introduce peers.'
      : 'Nearby room · guests join on the same Wi-Fi or phone hotspot.';
  } else {
    el.roomModeNote.textContent = online
      ? 'Across networks is the default. Live video and recordings travel directly between phones.'
      : 'Nearby uses the same Wi-Fi or phone hotspot. Media stays direct.';
  }
}

function updateTakeControls() {
  const guest = state.roomReady && state.id !== state.hostId;
  const audioRecording = state.nativeSoloKind === 'audio';
  const recording = state.roomReady ? state.takeStatus === 'recording' : Boolean(state.recording || (state.nativeSolo && !audioRecording));
  const localTake = !state.roomReady && (state.takeChanging || state.recordingStarting || recording || audioRecording);
  const changing = state.capturePending || state.roomConnecting || state.takeChanging ||
    state.recordingStarting || Boolean(state.recording?.finish) ||
    state.nativeSolo === 'starting' || state.nativeSolo === 'stopping';
  el.take.disabled = guest || audioRecording || changing;
  el.audioTake.hidden = roomSessionActive() || typeof window.RoomNative?.startNativeAudio !== 'function';
  el.audioTake.disabled = changing || recording;
  el.audioTake.dataset.icon = audioRecording ? 'stop' : 'microphone';
  el.audioTakeLabel.textContent = audioRecording ? 'Stop audio' : 'Record audio';
  el.camera.disabled = state.capturePending || state.roomConnecting || Boolean(state.nativeSolo);
  el.take.dataset.state = recording ? 'stop' : 'start';
  el.take.dataset.icon = guest ? 'radio' : recording ? 'stop' : 'camera';
  el.takeLabel.textContent = guest ? 'Host controls the take' : state.roomReady
    ? (recording ? 'Stop take' : 'Start take') : (recording ? 'Stop video' : 'Record video');
  el.host.disabled = state.roomReady || state.roomConnecting || localTake;
  el.join.disabled = state.roomReady || state.roomConnecting || localTake;
  updateRoomProfileControls();
}

function setTakeStatus(status, label, detail) {
  el.takeState.dataset.state = status;
  el.takeState.textContent = label;
  el.takeDetail.textContent = detail;
}

function idleTakeDetail() {
  if (!state.roomReady) return '';
  if (state.id === state.hostId) return 'Starts a recording on each phone with its camera and mic enabled.';
  return 'Enable your camera and mic. Your phone records when the host starts a take.';
}

function showRoom(snapshot) {
  const wasInRoom = state.roomReady;
  if (snapshot.id) state.id = String(snapshot.id);
  if (snapshot.hostId) state.hostId = String(snapshot.hostId);
  if (snapshot.roomId) state.roomId = String(snapshot.roomId);
  if (!state.roomId && state.hostId) state.roomId = state.hostId;
  if (snapshot.invite) state.invite = String(snapshot.invite);
  if (state.invite) {
    el.inviteValue.textContent = state.invite;
    el.inviteBox.hidden = false;
  }
  state.roomReady = !!(state.id && state.hostId);
  if (typeof snapshot.online === 'boolean') state.roomOnline = snapshot.online;
  else if (!state.roomReady) state.roomOnline = null;
  else if (state.roomOnline === null) state.roomOnline = el.roomModeOnline.checked;
  if (state.roomOnline === true) {
    state.localInterface = snapshot.localInterface || null;
    document.getElementById('local-interface-note')?.remove();
  } else addInterfaceHint(snapshot);
  el.camera.disabled = state.capturePending || state.roomConnecting;
  updateTakeControls();
  if (!wasInRoom && state.roomReady) setTakeStatus('idle', 'READY', idleTakeDetail());
  el.leave.hidden = !state.roomReady;
  el.roomModeOnline.disabled = state.roomReady;
  el.roomModeNearby.disabled = true;
  updateRoomModeNote();
  if (state.roomReady && el.inviteLabel) {
    el.inviteLabel.textContent = state.roomOnline ? 'Share this invite with guests on any network' : 'Share this invite with nearby guests';
  }
  renderParticipants(snapshot.peers || [], true);
  for (const peerId of state.mediaLinks.keys()) if (!state.peers.has(peerId)) state.mediaLinks.delete(peerId);
  updateMediaIndicator();
  if (state.roomReady && state.directPeers.size === 0) setStatusForRoom();
}

function setStatusForRoom() {
  const failed = [...state.pcs.values()].find((pc) => pc.connectionState === 'failed' || pc.iceConnectionState === 'failed');
  if (failed) {
    setStatus(`Direct WireGuard media failed for ${peerName(failed.peerId)}. Check the native peer route and try again.`, 'warn');
    return;
  }
  const waiting = [...state.pcs.values()].find((pc) => pc.remoteDescription && pc.mediaCandidatePending && pc.mediaOpenError);
  if (waiting) {
    setStatus(`Direct WireGuard to ${peerName(waiting.peerId)} is waiting for the native peer route: ${waiting.mediaOpenError}`, 'warn');
    return;
  }
  const connecting = [...state.pcs.values()].find((pc) => pc.remoteDescription && !isDirectWireGuardReady(pc.peerId));
  if (connecting) {
    setStatus(`Waiting for the authenticated Direct WireGuard link to ${peerName(connecting.peerId)}.`, 'warn');
    return;
  }
  const peers = state.peers.size;
  const emptyRoom = state.roomOnline
    ? 'Room is ready. Share the invite with your guests.'
    : 'Room is ready. Share the invite with nearby guests.';
  setStatus(peers ? `Room is ready. ${peers} other ${peers === 1 ? 'phone is' : 'phones are'} in the room.` : emptyRoom, 'good');
}

function renderParticipants(peers, coordinatorSnapshot = false) {
  const previous = new Map(state.peers);
  const next = new Map();
  for (const peer of peers) {
    if (!peer?.id || String(peer.id) === state.id) continue;
    const id = String(peer.id);
    next.set(id, { id, name: String(peer.name || 'Guest') });
  }
  if (coordinatorSnapshot) {
    state.roomRoster = new Set(next.keys());
    if (state.hostId && state.id !== state.hostId && state.roomRoster.has(state.hostId)) state.hostSeenInRoster = true;
    for (const [id, peer] of previous) {
      if (!next.has(id) && isDirectWireGuardReady(id)) next.set(id, peer);
    }
  }
  state.peers.clear();
  for (const [id, peer] of next) state.peers.set(id, peer);
  el.participants.textContent = '';
  if (!state.roomReady) {
    el.peerCount.textContent = '0';
    const empty = document.createElement('p'); empty.className = 'empty-copy'; empty.textContent = 'Your crew appears here when they join.';
    el.participants.append(empty);
    return;
  }
  const all = [{ id: state.id || 'self', name: cleanName(), self: true }, ...state.peers.values()];
  el.peerCount.textContent = String(Math.max(0, all.length - 1));
  for (const peer of all) {
    const chip = document.createElement('span');
    chip.className = 'participant-chip';
    chip.dataset.self = String(!!peer.self);
    chip.dataset.peer = peer.id;
    chip.dataset.state = peer.self || isDirectWireGuardReady(peer.id) ? 'connected' : 'waiting';
    const dot = document.createElement('span'); dot.className = 'peer-dot'; dot.setAttribute('aria-hidden', 'true');
    const label = document.createElement('span'); label.textContent = peer.name;
    chip.append(dot, label);
    el.participants.append(chip);
  }
  if (!all.length) {
    const empty = document.createElement('p'); empty.className = 'empty-copy'; empty.textContent = 'Your crew appears here when they join.';
    el.participants.append(empty);
  }
  for (const peer of state.peers.values()) ensurePeer(peer.id);
}

function peerName(id) { return state.peers.get(id)?.name || 'Guest'; }

async function hostRoom() {
  const profile = state.roomProfiles.find((entry) => entry.id === state.selectedRoomProfileId);
  if (!profile) {
    setStatus('Add a saved room and choose it before hosting.', 'warn');
    el.roomProfileName.focus();
    return;
  }
  if (!canHostRoomProfile()) return;
  state.roomConnecting = true;
  updateTakeControls();
  try {
    rememberName();
    const request = { op: 'host', name: cleanName(), online: true };
    const snapshot = await callRoomAsync(request);
    state.pollBackoffMs = 750;
    state.coordinatorOffline = false;
    showRoom(snapshot);
    state.activeRoomProfileId = profile?.id || null;
    renderRoomProfiles();
    if (!state.roomOnline && snapshot.localInterface?.ipv4) addInterfaceHint(snapshot);
    if (snapshot.invite) el.inviteInput.value = snapshot.invite;
    const label = profile ? `“${profile.name}” ` : '';
    if (state.roomOnline) setStatus(`${label}room hosted across networks. Share the invite; cameras connect directly.`, 'good');
    else setStatus(snapshot.localInterface?.ipv4 ? `${label}room hosted on ${snapshot.localInterface.ipv4}. Share the invite with nearby phones.` : `${label}room hosted nearby. Share the invite with phones on this Wi-Fi or hotspot.`, 'good');
    startPolling();
  } catch (error) {
    setStatus(error.message, 'error');
    showToast(error.message);
  } finally {
    state.roomConnecting = false;
    updateTakeControls();
  }
}

async function joinRoom() {
  if (el.join.disabled) return;
  const invite = cleanInvite(el.inviteInput.value);
  if (!invite) { setStatus('Paste the host invite code first.', 'warn'); el.inviteInput.focus(); return; }
  state.roomConnecting = true;
  updateTakeControls();
  try {
    rememberName();
    const snapshot = await callRoomAsync({ op: 'join', invite, name: cleanName() });
    state.pollBackoffMs = 750;
    state.coordinatorOffline = false;
    state.activeRoomProfileId = null;
    showRoom(snapshot);
    renderRoomProfiles();
    setStatus(`Joined the ${state.roomOnline ? 'across-networks' : 'nearby'} room. Enable your camera when you are ready.`, 'good');
    startPolling();
  } catch (error) {
    setStatus(error.message, 'error');
    showToast(error.message);
  } finally {
    state.roomConnecting = false;
    updateTakeControls();
  }
}

function startPolling() {
  if (state.pollTimer) clearTimeout(state.pollTimer);
  state.pollTimer = setTimeout(pollOnce, 0);
}

async function pollOnce() {
  if (!state.roomReady || state.polling) return;
  state.polling = true;
  const roomId = state.roomId;
  const wasOffline = state.coordinatorOffline;
  try {
    const snapshot = await callRoomAsync({ op: 'poll' });
    if (!state.roomReady || state.roomId !== roomId) return;
    state.coordinatorOffline = false;
    state.pollBackoffMs = 750;
    refreshMediaStatus();
    showRoom(snapshot);
    for (const signal of snapshot.signals || []) await acceptSignal(signal);
    await retryMediaCandidates();
    if (refreshMediaStatus()) pruneCoordinatorOmissions();
    syncTake(snapshot.take);
    const activeIds = new Set([...state.peers.keys()]);
    for (const [id, pc] of state.pcs) {
      if (!activeIds.has(id)) { pc.close(); state.pcs.delete(id); removeRemoteCard(id); }
    }
    updateHostAvailability();
    if (wasOffline && state.id === state.hostId) setStatus('Room coordination restored.', 'good');
  } catch {
    if (!state.roomReady || state.roomId !== roomId) return;
    state.coordinatorOffline = true;
    if (refreshMediaStatus()) pruneCoordinatorOmissions();
    renderParticipants([...state.peers.values()]);
    updateMediaIndicator();
    const retryMs = Math.min(Math.max(state.pollBackoffMs * 2, 1500), 15000);
    state.pollBackoffMs = retryMs;
    if (state.id !== state.hostId) updateHostAvailability(retryMs);
    else if (state.directPeers.size > 0) {
      setStatus(`Room coordination offline · direct links active. Retrying in ${Math.ceil(retryMs / 1000)} s.`, 'good');
    } else {
      setConnection('Room control offline', 'searching');
      setStatus(`Room coordination offline · retrying in ${Math.ceil(retryMs / 1000)} s.`, 'warn');
    }
  } finally {
    state.polling = false;
    if (state.roomReady) state.pollTimer = setTimeout(pollOnce, state.coordinatorOffline ? state.pollBackoffMs : 750);
  }
}

function makeSignalId() {
  if (crypto?.randomUUID) return crypto.randomUUID();
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

function decodeSignal(value) {
  if (typeof value === 'string') {
    try { return JSON.parse(value); } catch { return null; }
  }
  return value && typeof value === 'object' ? value : null;
}

async function sendSignal(to, message) {
  if (!to || !state.roomReady) return;
  if (message?.kind !== 'description' || !message.description) throw new Error('Room signaling accepts WebRTC descriptions only.');
  return callRoomAsync({ op: 'signal', to, message: { mid: makeSignalId(), ...message } });
}

function makePeerConnection(peerId) {
  if (!('RTCPeerConnection' in window)) throw new Error('This Android WebView has no WebRTC support.');
  const pc = new RTCPeerConnection({ iceServers: [], iceCandidatePoolSize: 0, bundlePolicy: 'max-bundle' });
  pc.peerId = peerId;
  pc.offerer = String(state.id) < String(peerId);
  pc.polite = !pc.offerer;
  pc.makingOffer = false;
  pc.ignoreOffer = false;
  pc.dataChannel = null;
  pc.mediaCandidateKey = '';
  pc.mediaCandidatePending = false;
  pc.mediaOpenError = '';
  pc.pendingLocalStream = null;
  if (pc.offerer) {
    pc.addTransceiver('audio', { direction: 'sendrecv' });
    pc.addTransceiver('video', { direction: 'sendrecv' });
  }
  pc.onnegotiationneeded = async () => {
    if (!pc.offerer || pc.signalingState === 'closed' || pc.makingOffer) return;
    try {
      pc.makingOffer = true;
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      const description = sanitizeDescription(pc.localDescription.toJSON ? pc.localDescription.toJSON() : pc.localDescription);
      await sendSignal(peerId, { kind: 'description', description });
    } catch (error) {
      setStatus(`Could not connect to ${peerName(peerId)}: ${error.message}`, 'warn');
    } finally { pc.makingOffer = false; }
  };
  pc.ontrack = (event) => attachRemoteVideo(peerId, event);
  pc.ondatachannel = (event) => attachDataChannel(peerId, event.channel);
  pc.onconnectionstatechange = () => {
    renderParticipants([...state.peers.values()]);
    refreshMediaStatus();
    updateMediaIndicator();
    if (pc.connectionState === 'failed') setStatus(`Could not establish the direct WireGuard media path to ${peerName(peerId)}.`, 'warn');
  };
  pc.oniceconnectionstatechange = () => {
    if (pc.iceConnectionState === 'failed') setStatus(`Direct WireGuard ICE failed for ${peerName(peerId)}.`, 'warn');
  };
  state.pcs.set(peerId, pc);
  if (state.localStream) addTracks(pc, state.localStream).catch((error) => setStatus(`Could not add this camera to the media session: ${error.message}`, 'warn'));
  if (pc.offerer && (peerId === state.hostId || state.id === state.hostId)) {
    attachDataChannel(peerId, pc.createDataChannel('castcorder-upload', { ordered: true }));
  }
  return pc;
}

function ensurePeer(peerId) {
  if (!peerId || peerId === state.id || !state.roomReady) return null;
  return state.pcs.get(peerId) || makePeerConnection(peerId);
}

function isDirectWireGuardReady(peerId) {
  return state.pcs.get(String(peerId))?.connectionState === 'connected'
    && state.mediaLinks.get(String(peerId))?.ready === true;
}

function updateHostAvailability(retryMs = 0) {
  if (!state.roomReady || state.id === state.hostId) return false;
  const hostPc = state.pcs.get(state.hostId);
  const hostFailed = hostPc?.connectionState === 'failed' || hostPc?.iceConnectionState === 'failed';
  const hostMissing = state.hostSeenInRoster && !state.roomRoster.has(state.hostId) && !isDirectWireGuardReady(state.hostId);
  const unavailable = state.coordinatorOffline || hostFailed || hostMissing;
  if (unavailable) {
    state.hostOfflineNotice = true;
    const retry = retryMs ? ` Retrying in ${Math.ceil(retryMs / 1000)} s.` : '';
    if (state.directPeers.size > 0) setStatus(`Host offline · direct links active.${retry}`, 'good');
    else setStatus(`Host offline · waiting for direct links.${retry}`, 'warn');
    if (state.directPeers.size === 0) setConnection('Host offline', 'searching');
    return true;
  }
  if (state.hostOfflineNotice) {
    state.hostOfflineNotice = false;
    setStatus(state.directPeers.size ? 'Room coordination restored · direct links remain active.' : 'Room coordination restored.', 'good');
  }
  return false;
}

function refreshMediaStatus() {
  if (!state.roomReady) {
    state.mediaLinks.clear();
    updateMediaIndicator();
    return true;
  }
  try {
    const snapshot = callRoom({ op: 'media_status' });
    const links = new Map();
    for (const link of Array.isArray(snapshot.links) ? snapshot.links : []) {
      const peer = String(link?.peer || '');
      if (!peer || !state.peers.has(peer)) continue;
      links.set(peer, {
        ready: link.ready === true,
        sent: Number.isFinite(Number(link.sent)) && Number(link.sent) >= 0 ? Number(link.sent) : 0,
        received: Number.isFinite(Number(link.received)) && Number(link.received) >= 0 ? Number(link.received) : 0,
      });
    }
    state.mediaLinks = links;
  } catch {
    state.mediaLinks.clear();
    updateMediaIndicator();
    return false;
  }
  updateMediaIndicator();
  return true;
}

function updateMediaIndicator() {
  const previous = state.directPeers;
  const current = new Set([...state.peers.keys()].filter(isDirectWireGuardReady));
  state.directPeers = current;
  for (const chip of el.participants.querySelectorAll('.participant-chip:not([data-self="true"])')) {
    chip.dataset.state = current.has(chip.dataset.peer) ? 'connected' : 'waiting';
  }
  if (!state.roomReady) {
    setConnection('Offline', 'offline');
    return;
  }
  const expected = state.peers.size;
  const direct = current.size;
  const verifying = [...state.pcs.values()].some((pc) => pc.remoteDescription && pc.signalingState !== 'closed')
    || [...state.mediaLinks.values()].some((link) => link.ready);
  const failed = [...state.pcs.values()].some((pc) => pc.connectionState === 'failed' || pc.iceConnectionState === 'failed');
  if (expected > 0 && direct === expected) setConnection('Direct WireGuard', 'connected');
  else if (direct > 0) setConnection(`Direct WireGuard ${direct}/${expected}`, 'searching');
  else if (failed) setConnection('WireGuard failed', 'searching');
  else if (verifying) setConnection('Verifying WireGuard', 'searching');
  else setConnection('Room active', 'connected');

  const evidence = [...current].map((peer) => {
    const link = state.mediaLinks.get(peer);
    return `${peerName(peer)}: ${link.sent} packets sent, ${link.received} received`;
  });
  el.connection.title = evidence.join(' · ');
  el.connection.setAttribute('aria-label', evidence.length ? `Direct WireGuard. ${evidence.join('. ')}` : el.connection.textContent);
  for (const peer of current) {
    if (previous.has(peer)) continue;
    const link = state.mediaLinks.get(peer);
    setStatus(`${peerName(peer)} · Direct WireGuard · ${link.sent} packets sent, ${link.received} received.`, 'good');
  }
  if (previous.size > 0 && current.size === 0) {
    setStatus('The authenticated WireGuard media path is not ready. Waiting for the peer route.', 'warn');
  }
}

// The native adapter owns the sole remote ICE endpoint; browser candidates stay local.
async function installMediaCandidate(pc) {
  if (!pc.remoteDescription || pc.signalingState === 'closed') return true;
  const endpoint = await callRoomAsync({ op: 'media_open', peer: pc.peerId });
  const candidate = makeMediaHostCandidate(pc.remoteDescription, endpoint);
  const key = `${candidate.usernameFragment || ''}:${candidate.sdpMid}:${endpoint.ip}:${endpoint.port}`;
  if (pc.mediaCandidateKey !== key) {
    await pc.addIceCandidate(candidate);
    pc.mediaCandidateKey = key;
  }
  pc.mediaCandidatePending = false;
  pc.mediaOpenError = '';
  return true;
}

async function attemptMediaCandidate(pc) {
  try {
    return await installMediaCandidate(pc);
  } catch (error) {
    const detail = error?.message || 'Native peer route unavailable.';
    if (pc.mediaOpenError !== detail) {
      pc.mediaOpenError = detail;
      setStatus(`Direct WireGuard to ${peerName(pc.peerId)} is waiting for the native peer route: ${detail}`, 'warn');
    }
    return false;
  }
}

async function retryMediaCandidates() {
  for (const [peerId, pc] of state.pcs) {
    if (state.peers.has(peerId) && pc.remoteDescription && pc.mediaCandidatePending) await attemptMediaCandidate(pc);
  }
}

function pruneCoordinatorOmissions() {
  const removed = [];
  for (const [peerId] of state.peers) {
    if (!state.roomRoster.has(peerId) && !isDirectWireGuardReady(peerId)) removed.push(peerId);
  }
  for (const peerId of removed) {
    state.peers.delete(peerId);
    state.mediaLinks.delete(peerId);
    state.pcs.get(peerId)?.close();
    state.pcs.delete(peerId);
    removeRemoteCard(peerId);
  }
  if (removed.length) {
    renderParticipants([...state.peers.values()]);
    updateMediaIndicator();
  }
}

async function addTracks(pc, stream) {
  pc.pendingLocalStream = stream;
  if (!pc.offerer && !pc.remoteDescription) return;
  for (const track of stream.getTracks()) {
    if (pc.getSenders().some((sender) => sender.track?.id === track.id)) continue;
    const transceiver = pc.getTransceivers().find((item) => item.receiver.track?.kind === track.kind &&
      (!item.sender.track || item.sender.track.readyState === 'ended'));
    if (transceiver?.sender?.replaceTrack) {
      transceiver.direction = 'sendrecv';
      await transceiver.sender.replaceTrack(track);
    } else if (pc.offerer) pc.addTrack(track, stream);
    else throw new Error(`The remote offer did not include a ${track.kind} media transceiver.`);
  }
}

function attachRemoteVideo(peerId, event) {
  let entry = state.remoteCards.get(peerId);
  if (!entry) {
    const card = document.createElement('article');
    card.className = 'video-card remote-card';
    card.dataset.peer = peerId;
    const video = document.createElement('video');
    video.autoplay = true; video.playsInline = true;
    const caption = document.createElement('div'); caption.className = 'video-caption';
    const dot = document.createElement('span'); dot.className = 'camera-dot';
    const label = document.createElement('span'); label.textContent = peerName(peerId);
    caption.append(dot, label); card.append(video, caption); el.grid.append(card);
    entry = { card, video };
    state.remoteCards.set(peerId, entry);
  }
  if (event.streams?.[0]) entry.video.srcObject = event.streams[0];
  else {
    const stream = entry.video.srcObject || new MediaStream();
    stream.addTrack(event.track);
    entry.video.srcObject = stream;
  }
  entry.video.play?.().catch(() => {});
}

function removeRemoteCard(peerId) {
  const entry = state.remoteCards.get(peerId);
  if (entry) entry.card.remove();
  state.remoteCards.delete(peerId);
}

async function acceptSignal(signal) {
  const from = String(signal?.from || '');
  const message = decodeSignal(signal?.message);
  if (!from || !message || from === state.id) return;
  const dedupe = `${from}:${message.mid || JSON.stringify(message)}`;
  if (state.seenSignals.has(dedupe)) return;
  state.seenSignals.add(dedupe);
  if (state.seenSignals.size > MAX_SEEN_SIGNALS) state.seenSignals.delete(state.seenSignals.values().next().value);
  const pc = ensurePeer(from);
  if (!pc) return;
  try {
    if (message.kind === 'description') {
      const description = sanitizeDescription(message.description);
      const collision = description.type === 'offer' && (pc.makingOffer || pc.signalingState !== 'stable');
      pc.ignoreOffer = !pc.polite && collision;
      if (pc.ignoreOffer) return;
      if (collision) await pc.setLocalDescription({ type: 'rollback' });
      await pc.setRemoteDescription(description);
      pc.mediaCandidatePending = true;
      await attemptMediaCandidate(pc);
      if (description.type === 'offer') {
        for (const transceiver of pc.getTransceivers()) {
          const kind = transceiver.receiver.track?.kind;
          if ((kind === 'audio' || kind === 'video') && transceiver.direction !== 'sendrecv') transceiver.direction = 'sendrecv';
        }
        if (pc.pendingLocalStream || state.localStream) await addTracks(pc, state.localStream || pc.pendingLocalStream);
        const answer = await pc.createAnswer();
        await pc.setLocalDescription(answer);
        const response = sanitizeDescription(pc.localDescription.toJSON ? pc.localDescription.toJSON() : pc.localDescription);
        await sendSignal(from, { kind: 'description', description: response });
      }
    } else if (message.kind === 'candidate') {
      // Never accept browser candidate signaling; the native peer route supplies this endpoint.
      return;
    }
  } catch (error) {
    if (!pc.ignoreOffer) setStatus(`Signaling with ${peerName(from)} failed: ${error.message}`, 'warn');
  }
}

function requestCapturePermissions() {
  if (typeof window.RoomNative?.ensureCapturePermissions !== 'function') return Promise.resolve();
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => {
      delete window.castcorderCaptureReply;
      reject(new Error('Android did not return a camera and microphone permission result.'));
    }, 120000);
    window.castcorderCaptureReply = (allowed) => {
      clearTimeout(timeout);
      delete window.castcorderCaptureReply;
      if (allowed) resolve();
      else reject(new DOMException('Allow camera and microphone in Castcorder’s Android permissions.', 'NotAllowedError'));
    };
    window.RoomNative.ensureCapturePermissions();
  });
}

function hasCaptureTracks(stream) {
  const live = (track) => track.enabled && track.readyState === 'live';
  return Boolean(stream?.getAudioTracks().some(live) && stream.getVideoTracks().some(live));
}

function prepareBackgroundCapture() {
  if (typeof window.RoomNative?.setBackgroundCapture !== 'function') return Promise.resolve(false);
  return new Promise((resolve) => {
    const timeout = setTimeout(() => {
      delete window.castcorderCaptureServiceReply;
      resolve(false);
    }, 8000);
    window.castcorderCaptureServiceReply = (ready) => {
      clearTimeout(timeout);
      delete window.castcorderCaptureServiceReply;
      resolve(ready);
    };
    window.RoomNative.setBackgroundCapture(true);
  });
}

function releaseCamera() {
  state.captureCanceled = true;
  for (const track of state.localStream?.getTracks() || []) track.stop();
  state.localStream = null;
  setActiveRoomCamera(null);
  el.localPreview.srcObject = null;
  el.localCard.dataset.state = 'off';
  el.localCameraLabel.textContent = 'Your camera · off';
  el.camera.querySelector('.control-label').textContent = 'Enable camera & mic';
  window.RoomNative?.setBackgroundCapture?.(false);
}

function nativeSoloChanged(phase, name = '', bytes = 0, error = '', kind = 'video') {
  const audioOnly = kind === 'audio';
  state.nativeSolo = ['starting', 'recording', 'stopping'].includes(phase) ? phase : null;
  state.nativeSoloKind = state.nativeSolo ? kind : null;
  el.localPreview.hidden = Boolean(state.nativeSolo) && !audioOnly;
  if (!state.nativeSolo || audioOnly) {
    el.nativePreview.hidden = true;
    el.nativePreview.removeAttribute('src');
    el.localCard.dataset.state = 'off';
    el.localCameraLabel.textContent = 'Your camera · off';
  }
  if (phase === 'starting') {
    setTakeStatus('starting', 'STARTING', audioOnly ? 'Starting the microphone.' : 'Starting the camera and microphone.');
  } else if (phase === 'recording') {
    if (!audioOnly) {
      el.localCard.dataset.state = 'recording';
      const targetFps = window.RoomNative?.nativeSoloFrameRate?.();
      el.localCameraLabel.textContent = targetFps > 0 ? `Your camera · ${targetFps} FPS` : 'Your camera · recording';
    }
    setTakeStatus('recording', audioOnly ? 'RECORDING AUDIO' : 'RECORDING VIDEO', 'Recording continues with the screen off.');
  } else if (phase === 'stopping') {
    setTakeStatus('saving', 'SAVING', 'Finishing the recording on this phone.');
  } else if (phase === 'saved') {
    refreshLocalDownloads();
    renderFiles();
    setTakeStatus('idle', 'SAVED', `${formatBytes(bytes)} saved to ${audioOnly ? 'Music' : 'Movies'} → Castcorder.`);
    setStatus(`${name} saved to Castcorder.`, 'good');
  } else if (phase === 'failed') {
    setTakeStatus('failed', 'FAILED', error);
    setStatus(error, 'error');
  }
  updateTakeControls();
}

async function startNativeSolo(kind = 'video') {
  try {
    if (kind === 'video') await requestCapturePermissions();
    releaseCamera();
    nativeSoloChanged('starting', '', 0, '', kind);
    const settings = JSON.stringify(recordingPreferences());
    if (kind === 'audio') window.RoomNative.startNativeAudio(cleanName(), settings);
    else window.RoomNative.startNativeSolo(cleanName(), settings);
  } catch (error) {
    nativeSoloChanged('failed', '', 0, error.message, kind);
  }
}

function stopNativeSolo() {
  const kind = state.nativeSoloKind || 'video';
  nativeSoloChanged('stopping', '', 0, '', kind);
  try { window.RoomNative.stopNativeSolo(); }
  catch (error) { nativeSoloChanged('failed', '', 0, error.message, kind); }
}

async function toggleAudio() {
  if (el.audioTake.hidden || el.audioTake.disabled) return;
  state.takeChanging = true;
  updateTakeControls();
  try {
    if (state.nativeSoloKind === 'audio') stopNativeSolo();
    else await startNativeSolo('audio');
  } finally {
    state.takeChanging = false;
    updateTakeControls();
  }
}

async function stopCamera() {
  const saved = stopLocalRecording();
  if (state.takeStatus === 'recording') state.finishedTakeId = state.takeId;
  releaseCamera();
  await saved;
  if (el.takeState.dataset.state !== 'failed') setStatus('Camera and microphone are off.', 'idle');
  updateTakeControls();
}

async function enableCamera(refreshInputs = false) {
  if (!refreshInputs && hasCaptureTracks(state.localStream)) return true;
  if (state.capturePending) return false;
  if (!navigator.mediaDevices?.getUserMedia) {
    setStatus('Camera access is unavailable in this WebView. Use the Android app with camera permission enabled.', 'error');
    return false;
  }
  state.capturePending = true;
  state.captureCanceled = false;
  el.camera.disabled = true;
  updateTakeControls();
  try {
    await requestCapturePermissions();
    if (state.captureCanceled) return false;
    for (const track of state.localStream?.getTracks() || []) track.stop();
    state.localStream = null;
    const backgroundReady = await prepareBackgroundCapture();
    if (state.captureCanceled) return false;
    const prefs = recordingPreferences();
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: prefs.webMicId ? { deviceId: { ideal: prefs.webMicId } } : true,
      video: { facingMode: { ideal: prefs.facingMode }, width: { ideal: 1280 }, height: { ideal: 720 },
        frameRate: { ideal: prefs.fps || 30, max: prefs.fps || 30 } },
    });
    if (state.captureCanceled) {
      for (const track of stream.getTracks()) track.stop();
      return false;
    }
    if (!hasCaptureTracks(stream)) {
      for (const track of stream.getTracks()) track.stop();
      throw new Error('Android did not provide both a live camera and microphone track.');
    }
    state.localStream = stream;
    el.localPreview.srcObject = stream;
    const camera = stream.getVideoTracks()[0];
    el.localPreview.dataset.mirrored = String((camera.getSettings().facingMode || prefs.facingMode) === 'user');
    setActiveRoomCamera(camera);
    await applyRoomCameraSettings(camera);
    el.localCard.dataset.state = state.recording ? 'recording' : 'on';
    el.localCameraLabel.textContent = 'Your camera · on';
    el.camera.querySelector('.control-label').textContent = 'Turn camera & mic off';
    await Promise.all([...state.pcs.values()].map((pc) => addTracks(pc, stream)));
    if (state.takeStatus === 'recording' && state.takeId) {
      await startLocalRecording(state.takeId);
    } else {
      setStatus(state.roomReady ? 'Camera and mic are on for this room.' : 'Camera and mic are on. Tap Start recording when ready.', 'good');
    }
    if (!backgroundReady && typeof window.RoomNative?.setBackgroundCapture === 'function') {
      showToast('Keep Castcorder open. Android could not start background camera access.');
    }
    return true;
  } catch (error) {
    releaseCamera();
    setStatus(`Could not start camera and microphone. ${error.message}`, 'error');
    showToast(error.name === 'NotAllowedError'
      ? 'Allow camera and microphone in Android settings, then try again.'
      : 'Camera or microphone could not start.');
    return false;
  } finally {
    state.capturePending = false;
    el.camera.disabled = state.roomConnecting;
    updateTakeControls();
  }
}

function chooseMimeType() {
  if (!window.MediaRecorder) throw new Error('MediaRecorder is unavailable in this Android WebView.');
  const choices = ['video/webm;codecs=vp8,opus', 'video/webm;codecs=vp9,opus', 'video/webm', 'video/mp4;codecs=avc1.42E01E,mp4a.40.2', 'video/mp4'];
  return choices.find((type) => MediaRecorder.isTypeSupported?.(type)) || '';
}

function recordingName(mime, createdAt) {
  const date = createdAt.replace(/[:.]/g, '-');
  const ext = mime.includes('mp4') ? 'mp4' : 'webm';
  return safeFileName(`${cleanName()}-${date}.${ext}`);
}

async function startLocalRecording(takeId, solo = false) {
  const roomId = solo ? null : state.roomId || state.hostId;
  const ownerId = solo ? null : state.id;
  const id = solo ? `local|${takeId}` : `${roomId}|${takeId}|${ownerId}`;
  if (state.recordingStarting || state.recording?.id === id || (!solo && state.finishedTakeId === takeId)) return;
  state.recordingStarting = true;
  updateTakeControls();
  let storedDraft = false;
  try {
    if (state.recording) await stopLocalRecording();
    const stream = state.localStream;
    if (!hasCaptureTracks(stream)) throw new Error('Enable both the camera and microphone.');
    const choice = chooseMimeType();
    const prefs = recordingPreferences();
    const options = { videoBitsPerSecond: prefs.bitrateBps, audioBitsPerSecond: prefs.audioBitrateBps };
    if (choice) options.mimeType = choice;
    const recorder = new MediaRecorder(stream, options);
    const mime = safeVideoMime((recorder.mimeType || choice || 'video/webm').split(';')[0]);
    const createdAt = new Date().toISOString();
    const file = {
      id, takeId, roomId, ownerId, ownerName: cleanName(), name: recordingName(mime, createdAt),
      mime, size: 0, sha256: '', complete: false, sent: false, createdAt,
    };
    setTakeStatus('starting', 'STARTING', 'Starting the camera and microphone recording.');
    await dbPut('recordings', file);
    storedDraft = true;
    if (stream !== state.localStream || (!solo && (!state.roomReady || state.takeId !== takeId ||
        state.takeStatus !== 'recording' || state.id !== ownerId))) {
      await dbDelete('recordings', id);
      return;
    }
    const active = { id, file, recorder, solo, size: 0, queue: Promise.resolve(), finish: null, error: null };
    active.stopped = new Promise((resolve) => recorder.addEventListener('stop', () => {
      resolve();
      if (state.recording === active && !active.finish) void stopLocalRecording();
    }, { once: true }));
    recorder.onstart = () => {
      if (state.recording !== active || active.finish) return;
      el.localCard.dataset.state = 'recording';
      setTakeStatus('recording', 'RECORDING', 'Recording camera and microphone on this phone.');
      setStatus('Recording camera and microphone on this phone.', 'good');
      renderFiles();
    };
    recorder.onerror = (event) => { active.error = event.error || new Error('MediaRecorder failed.'); };
    captureRecordingChunks(active);
    recorder.start(1000);
    state.recording = active;
  } catch (error) {
    if (storedDraft) await dbDelete('recordings', id).catch(() => {});
    if (!solo) state.finishedTakeId = takeId;
    const message = `Could not start recording. ${error.message}`;
    setTakeStatus('failed', 'FAILED', message);
    setStatus(message, 'error');
  } finally {
    state.recordingStarting = false;
    updateTakeControls();
  }
}

function captureRecordingChunks(active) {
  const { recorder, id, file } = active;
  recorder.ondataavailable = (event) => {
    if (!event.data || event.data.size === 0) return;
    active.queue = active.queue.then(async () => {
      if (active.error) return;
      if (active.size + event.data.size > MAX_RECORDING_BYTES) {
        active.limitReached = true;
        if (recorder.state !== 'inactive') recorder.stop();
        return;
      }
      if (active.size === 0 && event.data.type) {
        file.mime = safeVideoMime(event.data.type.split(';')[0]);
        file.name = recordingName(file.mime, file.createdAt);
      }
      const offset = active.size;
      const key = `${id}|${String(offset).padStart(16, '0')}`;
      await dbPut('recordingChunks', { key, recordingId: id, offset, size: event.data.size, blob: event.data });
      active.size += event.data.size;
      active.file.size = active.size;
      await dbPut('recordings', active.file);
      renderFiles();
    }).catch((error) => {
      active.error = error;
      if (recorder.state !== 'inactive') recorder.stop();
    });
  };
}

function stopLocalRecording() {
  const active = state.recording;
  if (!active) return Promise.resolve();
  if (!active.finish) {
    setTakeStatus('saving', 'SAVING', 'Finishing the recording on this phone.');
    active.finish = finishLocalRecording(active);
    updateTakeControls();
  }
  return active.finish;
}

async function finishLocalRecording(active) {
  try {
    if (active.recorder.state !== 'inactive') active.recorder.stop();
    await active.stopped;
    await active.queue;
    if (active.error) throw active.error;
    const chunks = await dbIndexAll('recordingChunks', 'recordingId', active.id);
    const hash = new Sha256();
    let size = 0;
    for (const chunk of chunks.sort((a, b) => a.offset - b.offset)) {
      if (chunk.offset !== size) throw new Error('The recording storage has a gap.');
      const bytes = new Uint8Array(await chunk.blob.arrayBuffer());
      hash.update(bytes);
      size += bytes.byteLength;
    }
    if (!size) throw new Error('The recorder produced no audio or video data.');
    Object.assign(active.file, {
      size, sha256: hash.digest(), complete: true, status: 'ready', finishedAt: new Date().toISOString(),
    });
    await dbPut('recordings', active.file);
    const message = active.limitReached ? 'Recording saved at the 4 GB limit.' :
      `${formatBytes(size)} saved on this phone. Use Save to copy it to the Castcorder album.`;
    setTakeStatus('idle', 'SAVED', message);
    setStatus(message, 'good');
    if (!active.solo && state.id !== state.hostId) sendPendingRecordings();
  } catch (error) {
    const message = `Could not finish recording. ${error.message}`;
    setTakeStatus('failed', 'FAILED', message);
    setStatus(message, 'error');
  } finally {
    if (active.solo) releaseCamera();
    else state.finishedTakeId = active.file.takeId;
    if (state.recording === active) state.recording = null;
    el.localCard.dataset.state = state.localStream ? 'on' : 'off';
    updateTakeControls();
    renderFiles();
  }
}

function syncTake(take) {
  if (!state.roomReady || !take?.id || !take?.state) return;
  const id = String(take.id);
  if (take.state === 'start') {
    if (state.takeId !== id) {
      state.finishedTakeId = null;
      setTakeStatus('starting', 'TAKE STARTED', 'Enable your camera and mic to record this take.');
    }
    state.takeStatus = 'recording';
    state.takeId = id;
    if (hasCaptureTracks(state.localStream)) void startLocalRecording(id);
  } else if (take.state === 'stop' && state.takeId === id && state.takeStatus === 'recording') {
    state.takeStatus = 'idle';
    if (state.recording) void stopLocalRecording();
    else if (state.finishedTakeId !== id) setTakeStatus('idle', 'READY', idleTakeDetail());
  }
  updateTakeControls();
}

async function toggleTake() {
  if (el.take.disabled) return;
  state.takeChanging = true;
  updateTakeControls();
  try {
    if (!state.roomReady) {
      if (state.nativeSolo) {
        stopNativeSolo();
      } else if (typeof window.RoomNative?.startNativeSolo === 'function') {
        await startNativeSolo();
      } else if (state.recording) await stopLocalRecording();
      else if (await enableCamera()) await startLocalRecording(makeSignalId(), true);
    } else if (state.takeStatus === 'recording') {
      const snapshot = await callRoomAsync({ op: 'take', state: 'stop' });
      syncTake(snapshot.take || { id: state.takeId, state: 'stop' });
    } else if (await enableCamera()) {
      const snapshot = await callRoomAsync({ op: 'take', state: 'start' });
      if (snapshot.take?.id) syncTake(snapshot.take);
      else setStatus('Take start sent. Waiting for the room control service to confirm it.', 'good');
    }
  } catch (error) {
    setStatus(`Could not change take state: ${error.message}`, 'error');
  } finally {
    state.takeChanging = false;
    updateTakeControls();
  }
}

function attachDataChannel(peerId, channel) {
  if (!channel) return;
  channel.binaryType = 'arraybuffer';
  channel.bufferedAmountLowThreshold = 128 * 1024;
  channel.peerId = peerId;
  channel.onopen = () => {
    setStatus(peerId === state.hostId ? 'Recording upload channel to host is ready.' : `${peerName(peerId)} media channel is ready.`, 'good');
    if (peerId === state.hostId) sendPendingRecordings();
  };
  channel._receiveQueue = Promise.resolve();
  channel.onmessage = (event) => {
    channel._receiveQueue = channel._receiveQueue.then(async () => {
      if (typeof event.data !== 'string') {
        if (state.id === state.hostId) await receiveChunk(peerId, channel, event.data);
        return;
      }
      let message;
      try { message = JSON.parse(event.data); } catch { return; }
      if (message.type === 'file-start' && state.id === state.hostId) await receiveStart(peerId, channel, message);
      else if (message.type === 'file-end' && state.id === state.hostId) await receiveEnd(peerId, channel, message);
      else handleSenderMessage(peerId, message);
    }).catch((error) => {
      const receiver = state.receivers.get(peerId);
      setStatus(`Transfer could not continue: ${error.message}`, 'error');
      sendChannel(channel, { type: 'file-error', fileId: receiver?.meta.id || channel._lastTransferId, reason: error.message });
    });
  };
  channel.onclose = () => {
    if (peerId === state.hostId) setStatus('Host upload link closed. Your original recording is still saved here.', 'warn');
    if (state.activeUpload?.channel === channel) uploadFailed(state.activeUpload, new Error('Direct upload link closed.'));
  };
  if (channel.readyState === 'open') channel.onopen?.();
  const pc = state.pcs.get(peerId);
  if (pc) pc.dataChannel = channel;
}

function sendChannel(channel, message) {
  if (!channel || channel.readyState !== 'open') return false;
  try { channel.send(JSON.stringify(message)); return true; }
  catch { return false; }
}

async function receiveStart(peerId, channel, message) {
  channel._lastTransferId = String(message.id || '');
  if (message.type !== 'file-start' || !message.id || !message.takeId || !Number.isSafeInteger(message.size) || message.size <= 0 || message.size > MAX_RECORDING_BYTES) {
    throw new Error('The sender metadata is invalid or exceeds the 4 GB limit.');
  }
  const expectedId = `${state.roomId}|${message.takeId}|${peerId}`;
  if (message.id !== expectedId || message.roomId !== state.roomId || message.ownerId !== peerId || !/^[0-9a-f]{64}$/i.test(message.sha256 || '')) {
    throw new Error('The recording does not match this room and sending phone.');
  }
  const mime = safeVideoMime(message.mime);
  const name = safeVideoFileName(message.name, mime);
  channel._lastTransferId = message.id;
  const prior = await dbGet('transfers', message.id);
  const meta = {
    id: message.id, roomId: state.roomId, takeId: String(message.takeId), ownerId: peerId, ownerName: safeFileName(message.ownerName || peerName(peerId)),
    name, mime, size: message.size, sha256: String(message.sha256).toLowerCase(),
    received: prior?.received || 0, complete: !!prior?.complete, verified: !!prior?.verified, createdAt: prior?.createdAt || new Date().toISOString(),
  };
  if (prior && (prior.size !== meta.size || prior.sha256 !== meta.sha256 || prior.ownerId !== peerId)) throw new Error('A retry did not match the original recording metadata.');
  await dbPut('transfers', meta);
  const receiver = { meta, channel };
  state.receivers.set(peerId, receiver);
  if (meta.complete && meta.verified) {
    sendChannel(channel, { type: 'receipt', fileId: meta.id, size: meta.size, sha256: meta.sha256 });
    state.receivers.delete(peerId);
    return;
  }
  sendChannel(channel, { type: 'file-ready', fileId: meta.id, offset: meta.received });
  renderFiles();
}

async function receiveChunk(peerId, channel, data) {
  const receiver = state.receivers.get(peerId);
  if (!receiver) throw new Error('No active recording transfer was announced.');
  const bytes = data instanceof ArrayBuffer ? new Uint8Array(data) : ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : null;
  if (!bytes || !bytes.length) return;
  const meta = receiver.meta;
  if (meta.received + bytes.length > meta.size) throw new Error('Incoming recording exceeded its announced size.');
  const offset = meta.received;
  const key = `${meta.id}|${String(offset).padStart(16, '0')}`;
  await dbPut('transferChunks', { key, fileId: meta.id, offset, data: bytes.slice().buffer });
  meta.received += bytes.length;
  await dbPut('transfers', meta);
  sendChannel(channel, { type: 'file-ack', fileId: meta.id, offset: meta.received });
  updateFileProgress(meta.id, meta.received / meta.size);
}

async function receiveEnd(peerId, channel, message) {
  const receiver = state.receivers.get(peerId);
  if (!receiver || receiver.meta.id !== message.fileId) throw new Error('No matching upload was in progress.');
  const meta = receiver.meta;
  if (meta.complete && meta.verified) {
    sendChannel(channel, { type: 'receipt', fileId: meta.id, size: meta.size, sha256: meta.sha256 });
    state.receivers.delete(peerId);
    return;
  }
  if (meta.received !== meta.size) {
    sendChannel(channel, { type: 'file-ready', fileId: meta.id, offset: meta.received });
    return;
  }
  const hash = new Sha256();
  let size = 0;
  await iterateIndex('transferChunks', 'fileId', meta.id, (chunk) => {
    if (chunk.offset !== size) throw new Error('Incoming recording contains a gap.');
    hash.update(new Uint8Array(chunk.data)); size += chunk.data.byteLength;
  });
  const actual = hash.digest();
  if (size !== meta.size || actual !== meta.sha256 || message.sha256 !== meta.sha256) {
    throw new Error('The host digest check failed. The sender copy has been kept.');
  }
  meta.complete = true; meta.verified = true; meta.receivedAt = new Date().toISOString();
  await dbPut('transfers', meta);
  sendChannel(channel, { type: 'receipt', fileId: meta.id, size: meta.size, sha256: actual });
  state.receivers.delete(peerId);
  renderFiles();
  showToast(`Verified ${meta.name} from ${meta.ownerName}.`);
}

function handleSenderMessage(peerId, message) {
  if (!message.fileId) return;
  const upload = state.uploading.get(message.fileId);
  if (!upload) return;
  if (message.type === 'file-ready') {
    upload.offset = Math.max(0, Math.min(upload.file.size, Number(message.offset) || 0));
    upload.ended = false;
    pumpUpload(upload).catch((error) => uploadFailed(upload, error));
  } else if (message.type === 'file-ack') {
    upload.offset = Math.max(upload.offset || 0, Number(message.offset) || 0);
    updateFileProgress(message.fileId, upload.offset / upload.file.size);
  } else if (message.type === 'receipt') {
    if (message.sha256 !== upload.file.sha256 || Number(message.size) !== upload.file.size) {
      uploadFailed(upload, new Error('Host receipt did not match the recording digest.'));
      return;
    }
    upload.file.sent = true; upload.file.status = 'sent'; upload.file.receiptAt = new Date().toISOString();
    dbPut('recordings', upload.file).catch((error) => setStatus(`Could not save delivery receipt: ${error.message}`, 'error'));
    state.uploading.delete(message.fileId);
    renderFiles();
    showToast('Host verified your recording. Your local copy is kept.');
    finishUpload(upload);
  } else if (message.type === 'file-error') {
    uploadFailed(upload, new Error(message.reason || 'Host rejected this upload.'));
  }
}

async function sendPendingRecordings() {
  if (state.id === state.hostId || !state.roomReady || state.id === null) return;
  const pc = state.pcs.get(state.hostId);
  const channel = pc?.dataChannel;
  if (!channel || channel.readyState !== 'open') return;
  let recordings;
  try { recordings = await dbAll('recordings'); }
  catch (error) { setStatus(`Could not open local recordings: ${error.message}`, 'error'); return; }
  const roomId = state.roomId || state.hostId;
  for (const file of recordings) {
    if (file.complete && !file.sent && file.roomId === roomId && file.ownerId === state.id) enqueueUpload(file, channel);
  }
}

function enqueueUpload(file, channel) {
  if (!file?.complete || file.sent || !state.roomReady || file.roomId !== (state.roomId || state.hostId) || file.ownerId !== state.id || state.uploading.has(file.id)) return;
  const upload = { file, channel, offset: 0, sending: false, ended: false, queued: true };
  state.uploading.set(file.id, upload);
  if (state.activeUpload) { state.uploadQueue.push(upload); renderFiles(); return; }
  startUpload(upload);
}

function startUpload(upload) {
  if (!upload || upload.channel.readyState !== 'open') { uploadFailed(upload, new Error('The direct upload channel is not open.')); return; }
  state.activeUpload = upload;
  upload.queued = false;
  const { file, channel } = upload;
  const started = sendChannel(channel, {
    type: 'file-start', id: file.id, roomId: file.roomId, takeId: file.takeId, ownerId: file.ownerId,
    ownerName: file.ownerName, name: file.name, mime: file.mime, size: file.size, sha256: file.sha256,
  });
  if (!started) { uploadFailed(upload, new Error('Could not announce the recording to the host.')); return; }
  file.status = 'uploading';
  renderFiles();
}

function finishUpload(upload) {
  if (state.activeUpload === upload) state.activeUpload = null;
  const next = state.uploadQueue.shift();
  if (next) startUpload(next);
}

async function pumpUpload(upload) {
  if (!upload || upload.sending || upload.ended || upload.channel.readyState !== 'open') return;
  upload.sending = true;
  try {
    const channel = upload.channel;
    const file = upload.file;
    const start = Math.min(upload.offset, file.size);
    for (let offset = start; offset < file.size; offset += CHUNK_SIZE) {
      while (channel.readyState === 'open' && channel.bufferedAmount > 384 * 1024) await new Promise((resolve) => {
        const timer = setTimeout(resolve, 80);
        const prior = channel.onbufferedamountlow;
        channel.onbufferedamountlow = () => { clearTimeout(timer); channel.onbufferedamountlow = prior; resolve(); };
      });
      if (channel.readyState !== 'open') throw new Error('Direct upload paused because the host link closed.');
      const bytes = await readLocalRange(file.id, offset, Math.min(file.size, offset + CHUNK_SIZE));
      channel.send(bytes);
      updateFileProgress(file.id, Math.min(file.size, offset + bytes.byteLength) / file.size);
    }
    if (channel.readyState !== 'open') throw new Error('Direct upload paused because the host link closed.');
    sendChannel(channel, { type: 'file-end', fileId: file.id, sha256: file.sha256 });
    upload.ended = true;
  } finally { upload.sending = false; }
}

async function readLocalRange(recordingId, start, end) {
  const chunks = (await dbIndexAll('recordingChunks', 'recordingId', recordingId)).sort((a, b) => a.offset - b.offset);
  const pieces = [];
  for (const chunk of chunks) {
    const chunkEnd = chunk.offset + chunk.size;
    if (chunkEnd <= start) continue;
    if (chunk.offset >= end) break;
    const from = Math.max(start, chunk.offset) - chunk.offset;
    const to = Math.min(end, chunkEnd) - chunk.offset;
    pieces.push(chunk.blob.slice(from, to));
  }
  const bytes = new Uint8Array(await new Blob(pieces).arrayBuffer());
  if (bytes.byteLength !== end - start) throw new Error('Local recording chunk index has a gap.');
  return bytes.buffer;
}

function uploadFailed(upload, error) {
  if (!upload || !state.uploading.has(upload.file.id)) return;
  state.uploading.delete(upload.file.id);
  upload.file.status = 'ready';
  dbPut('recordings', upload.file).catch(() => {});
  renderFiles();
  setStatus(`Upload paused; your copy is safe on this phone. ${error?.message || ''}`.trim(), 'warn');
  finishUpload(upload);
}

function renderFiles() {
  dbAll('recordings').then((files) => {
    const nativeDownloads = state.localDownloads.filter((file) => file.nativeSolo);
    state.localRecordings = files.sort((a, b) => String(b.createdAt || '').localeCompare(String(a.createdAt || '')));
    el.localFileCount.textContent = String(state.localRecordings.filter((file) => file.complete).length + nativeDownloads.length);
    el.localFiles.textContent = '';
    const visible = state.localRecordings.filter((file) => file.size > 0);
    if (!visible.length && !nativeDownloads.length) {
      const empty = document.createElement('p'); empty.className = 'empty-copy'; empty.textContent = 'Finished recordings appear here.';
      el.localFiles.append(empty);
    }
    for (const file of nativeDownloads) {
      el.localFiles.append(makeLocalRow({ ...file, id: `native-${file.collection}-${file.id}`, mediaStore: file, complete: true, exported: true }));
    }
    for (const file of visible) el.localFiles.append(makeLocalRow(file));
  }).catch((error) => setStatus(`Local video storage is unavailable: ${error.message}`, 'error'));
  dbAll('transfers').then((files) => {
    state.receivedTransfers = files.sort((a, b) => String(b.createdAt || '').localeCompare(String(a.createdAt || '')));
    el.receivedCount.textContent = String(state.receivedTransfers.filter((file) => file.verified).length);
    el.receivedFiles.textContent = '';
    if (!state.receivedTransfers.length) {
      const empty = document.createElement('p'); empty.className = 'empty-copy'; empty.textContent = 'Verified guest videos will appear here on the host phone.';
      el.receivedFiles.append(empty);
    }
    for (const file of state.receivedTransfers) el.receivedFiles.append(makeReceivedRow(file));
  }).catch((error) => setStatus(`Received video storage is unavailable: ${error.message}`, 'error'));
}

function refreshLocalDownloads() {
  if (typeof window.RoomNative?.localDownloads !== 'function') return;
  try { state.localDownloads = JSON.parse(window.RoomNative.localDownloads()); }
  catch { state.localDownloads = []; }
}

function findExport(file) {
  return file.mediaStore || (file.exported ? state.localDownloads.find((download) => download.name === file.name) : null);
}

function chunkStorage(kind) {
  return kind === 'local'
    ? { files: 'recordings', chunks: 'recordingChunks', index: 'recordingId' }
    : { files: 'transfers', chunks: 'transferChunks', index: 'fileId' };
}

let playbackUrl;
let pendingDelete;

async function playRecording(file, kind) {
  const exported = findExport(file);
  if (exported?.collection === 'audios') {
    if (window.RoomNative?.playLocalAudio) window.RoomNative.playLocalAudio(exported.id, exported.collection);
    else showToast('Android could not open this audio recording.');
    return;
  }
  if (exported && window.RoomNative?.playLocalVideo) {
    window.RoomNative.playLocalVideo(exported.id, exported.collection || 'downloads');
    return;
  }
  if (file.nativeSolo) return;
  const dialog = $('recording-preview-dialog');
  const video = $('recording-preview');
  if (dialog.open) return;
  $('recording-preview-heading').textContent = file.name;
  dialog.showModal();
  try {
    const store = chunkStorage(kind);
    const chunks = await dbIndexAll(store.chunks, store.index, file.id);
    if (!dialog.open) return;
    const media = new Blob(chunks.sort((a, b) => a.offset - b.offset).map((chunk) => chunk.blob || chunk.data),
      { type: safeVideoMime(file.mime) });
    if (media.size !== file.size) throw new Error('The recording file is incomplete.');
    playbackUrl = URL.createObjectURL(media);
    video.src = playbackUrl;
    await video.play();
  } catch (error) {
    if (dialog.open) dialog.close();
    showToast(`Could not play the recording. ${error.message}`);
  }
}

function askToDelete(file, kind) {
  const dialog = $('delete-recording-dialog');
  if (dialog.open || state.uploading.has(file.id) || state.receivers.has(file.id) ||
      state.recording?.id === file.id) return;
  pendingDelete = { file, kind };
  $('delete-recording-description').textContent = `${file.name || 'This recording'} will be removed from this phone.`;
  dialog.showModal();
}

async function deleteRecording(file, kind) {
  if (state.uploading.has(file.id) || state.receivers.has(file.id) || state.recording?.id === file.id) {
    throw new Error('Wait for this recording to finish.');
  }
  const exported = findExport(file);
  if (exported) {
    const result = exported.collection === 'audios'
      ? window.RoomNative?.deleteLocalAudio?.(exported.id, exported.collection)
      : window.RoomNative?.deleteLocalVideo?.(exported.id, exported.collection || 'downloads');
    if (result !== 'OK') throw new Error(String(result || 'Could not remove the saved recording.').replace(/^ERROR:\s*/i, ''));
  }
  if (!file.nativeSolo) {
    const store = chunkStorage(kind);
    const db = await dbPromise;
    await new Promise((resolve, reject) => {
      const transaction = db.transaction([store.files, store.chunks], 'readwrite');
      transaction.oncomplete = resolve;
      transaction.onabort = () => reject(transaction.error || new Error('Could not remove the local recording.'));
      const chunks = transaction.objectStore(store.chunks);
      const entries = chunks.index(store.index).openKeyCursor(IDBKeyRange.only(file.id));
      entries.onsuccess = () => {
        const entry = entries.result;
        if (entry) {
          chunks.delete(entry.primaryKey);
          entry.continue();
        }
      };
      transaction.objectStore(store.files).delete(file.id);
    });
  }
  refreshLocalDownloads();
  renderFiles();
  showToast('Recording deleted.');
}

function bindRecordingRow(row, file, kind, playable) {
  row.dataset.playable = String(playable);
  if (file.collection === 'audios') row.dataset.media = 'audio';
  row.tabIndex = 0;
  const isAction = (event) => Boolean(event.target.closest('button'));
  let press;
  let start;
  let lastLongPress = 0;
  const cancel = () => { clearTimeout(press); start = null; };
  const longPress = () => {
    lastLongPress = Date.now();
    askToDelete(file, kind);
  };
  row.addEventListener('pointerdown', (event) => {
    cancel();
    if (!event.isPrimary || event.button !== 0 || isAction(event)) return;
    start = [event.clientX, event.clientY];
    press = setTimeout(longPress, 550);
  });
  row.addEventListener('pointermove', (event) => {
    if (start && Math.hypot(event.clientX - start[0], event.clientY - start[1]) > 10) cancel();
  });
  for (const event of ['pointerup', 'pointercancel', 'pointerleave']) row.addEventListener(event, cancel);
  row.addEventListener('contextmenu', (event) => {
    if (isAction(event)) return;
    event.preventDefault();
    cancel();
    if (Date.now() - lastLongPress > 800) longPress();
  });
  row.addEventListener('click', (event) => {
    if (playable && !isAction(event) && Date.now() - lastLongPress > 800) void playRecording(file, kind);
  });
  row.addEventListener('keydown', (event) => {
    if (event.target !== row) return;
    if (playable && ['Enter', ' '].includes(event.key)) {
      event.preventDefault();
      void playRecording(file, kind);
    } else if (event.key === 'Delete') {
      event.preventDefault();
      askToDelete(file, kind);
    }
  });
}

function initializeRecordingControls() {
  const dialog = $('recording-preview-dialog');
  $('close-recording-preview').addEventListener('click', () => dialog.close());
  dialog.addEventListener('close', () => {
    const video = $('recording-preview');
    video.pause();
    video.removeAttribute('src');
    video.load();
    if (playbackUrl) URL.revokeObjectURL(playbackUrl);
    playbackUrl = undefined;
  });
  $('recording-preview').addEventListener('error', () => {
    if (dialog.open) showToast('The recording could not be decoded.');
  });
  const deletion = $('delete-recording-dialog');
  $('cancel-delete-recording').addEventListener('click', () => deletion.close());
  $('confirm-delete-recording').addEventListener('click', async () => {
    const target = pendingDelete;
    if (!target) return;
    deletion.close();
    try { await deleteRecording(target.file, target.kind); }
    catch (error) { showToast(error.message); }
  });
  deletion.addEventListener('close', () => { pendingDelete = null; });
  window.castcorderCloseMediaOverlay = () => {
    const open = [deletion, dialog, $('camera-settings-dialog'), $('settings-dialog')].find((panel) => panel.open);
    if (!open) return false;
    open.close();
    return true;
  };
}

function makeLocalRow(file) {
  const row = document.createElement('article'); row.className = 'file-row'; row.dataset.fileId = file.id;
  const upload = state.uploading.get(file.id);
  row.dataset.state = upload ? 'uploading' : file.exported ? 'exported' : file.sent ? 'sent' : state.recording?.id === file.id ? 'recording' : file.complete ? 'ready' : 'partial';
  const main = document.createElement('div'); main.className = 'file-main';
  const name = document.createElement('div'); name.className = 'file-name'; name.textContent = file.name || 'Phone recording';
  const meta = document.createElement('div'); meta.className = 'file-meta';
  meta.textContent = upload ? upload.queued ? `${formatBytes(file.size)} · queued for direct upload` : `${formatBytes(upload.offset || 0)} of ${formatBytes(file.size)} sent · waiting for host verification` : file.exported ? `${formatBytes(file.size)} · Castcorder album` : file.sent ? `${formatBytes(file.size)} · host verified · local copy kept` : file.complete ? `${formatBytes(file.size)} · saved on this phone` : `${formatBytes(file.size)} · recording interrupted`;
  main.append(name, meta);
  if (upload) {
    const track = document.createElement('div'); track.className = 'progress-track';
    const fill = document.createElement('div'); fill.className = 'progress-fill'; fill.style.width = `${Math.max(0, Math.min(100, (upload.offset || 0) / file.size * 100))}%`;
    track.append(fill); main.append(track);
  }
  const button = document.createElement('button'); button.type = 'button'; button.className = 'file-action';
  const label = actionLabel('');
  if (upload) { label.textContent = 'Sending'; button.disabled = true; }
  else if (!file.complete) { label.textContent = 'Partial'; button.disabled = true; }
  else if (file.exported) { bindRecordingRow(row, file, 'local', true); row.append(main); return row; }
  else if (state.roomReady && state.id !== state.hostId && !file.sent && file.roomId === (state.roomId || state.hostId) && file.ownerId === state.id) { label.textContent = 'Send'; button.addEventListener('click', () => sendFileNow(file.id)); }
  else { label.textContent = 'Save'; button.addEventListener('click', () => exportLocal(file.id)); }
  button.dataset.icon = label.textContent === 'Save' ? 'save' : label.textContent === 'Send' ? 'right' : 'radio';
  button.append(label);
  row.append(main, button);
  bindRecordingRow(row, file, 'local', Boolean(file.complete));
  return row;
}

function makeReceivedRow(file) {
  const row = document.createElement('article'); row.className = 'file-row'; row.dataset.fileId = file.id;
  row.dataset.state = file.exported ? 'exported' : file.verified ? 'verified' : 'partial';
  const main = document.createElement('div'); main.className = 'file-main';
  const name = document.createElement('div'); name.className = 'file-name'; name.textContent = file.name || 'Guest recording';
  const meta = document.createElement('div'); meta.className = 'file-meta';
  meta.textContent = file.verified ? `${file.ownerName} · ${formatBytes(file.size)} · digest verified` : `${file.ownerName} · ${formatBytes(file.received || 0)} of ${formatBytes(file.size)} received`;
  main.append(name, meta);
  const button = document.createElement('button'); button.type = 'button'; button.className = 'file-action';
  const label = actionLabel('');
  if (!file.verified) { label.textContent = 'Receiving'; button.disabled = true; }
  else if (file.exported) { bindRecordingRow(row, file, 'received', true); row.append(main); return row; }
  else { label.textContent = 'Save'; button.addEventListener('click', () => exportReceived(file.id)); }
  button.dataset.icon = label.textContent === 'Save' ? 'save' : 'receive';
  button.append(label);
  row.append(main, button);
  bindRecordingRow(row, file, 'received', Boolean(file.verified));
  return row;
}

async function sendFileNow(id) {
  const file = await dbGet('recordings', id);
  if (!file) return;
  const channel = state.pcs.get(state.hostId)?.dataChannel;
  if (!channel || channel.readyState !== 'open') {
    setStatus('The direct upload link to the host is not ready yet.', 'warn');
    return;
  }
  enqueueUpload(file, channel);
}

function toBase64(bytes) {
  let binary = '';
  for (let offset = 0; offset < bytes.length; offset += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(offset, Math.min(offset + 0x8000, bytes.length)));
  }
  return btoa(binary);
}

function beginNativeExport(name, mime) {
  if (!window.RoomNative?.beginExport) throw new Error('Android export is not available in this build.');
  const contentType = safeVideoMime(mime);
  const fileName = safeVideoFileName(name, contentType);
  const id = exportResult(window.RoomNative.beginExport(fileName, contentType), 'Starting export');
  if (!id) throw new Error('Android did not create a video file.');
  return id;
}

function writeNativeExport(id, bytes) {
  const result = exportResult(window.RoomNative.writeExport(id, toBase64(bytes)), 'Writing export');
  if (result && result !== 'OK' && result !== 'true') throw new Error(`Unexpected export response: ${result}`);
}

async function exportLocal(id) {
  let exportId = null;
  try {
    const file = await dbGet('recordings', id);
    if (!file?.complete) throw new Error('This recording is not complete yet.');
    exportId = beginNativeExport(file.name, file.mime);
    const hash = new Sha256();
    let size = 0;
    const chunks = (await dbIndexAll('recordingChunks', 'recordingId', id)).sort((a, b) => a.offset - b.offset);
    for (const chunk of chunks) {
      const bytes = new Uint8Array(await chunk.blob.arrayBuffer());
      hash.update(bytes); size += bytes.byteLength; writeNativeExport(exportId, bytes);
    }
    if (size !== file.size || hash.digest() !== file.sha256) throw new Error('Local file digest check failed; export was discarded.');
    const result = exportResult(window.RoomNative.finishExport(exportId), 'Finishing export');
    if (result && result !== 'OK' && result !== 'true') throw new Error(`Unexpected export response: ${result}`);
    file.exported = true;
    await dbPut('recordings', file);
    refreshLocalDownloads();
    setStatus('Recording saved to Movies → Castcorder.', 'good');
    showToast('Saved to Castcorder.');
  } catch (error) {
    if (exportId) { try { window.RoomNative.abortExport(exportId); } catch { /* best effort cleanup */ } }
    setStatus(`Could not export recording: ${error.message}`, 'error');
  } finally { renderFiles(); }
}

async function exportReceived(id) {
  let exportId = null;
  try {
    const file = await dbGet('transfers', id);
    if (!file?.verified || !file.complete) throw new Error('This guest recording has not passed host verification.');
    exportId = beginNativeExport(file.name, file.mime);
    const hash = new Sha256();
    let size = 0;
    await iterateIndex('transferChunks', 'fileId', id, (chunk) => {
      const bytes = new Uint8Array(chunk.data);
      hash.update(bytes); size += bytes.byteLength; writeNativeExport(exportId, bytes);
    });
    if (size !== file.size || hash.digest() !== file.sha256) throw new Error('Received file digest check failed; export was discarded.');
    const result = exportResult(window.RoomNative.finishExport(exportId), 'Finishing export');
    if (result && result !== 'OK' && result !== 'true') throw new Error(`Unexpected export response: ${result}`);
    file.exported = true; file.exportedAt = new Date().toISOString();
    await dbPut('transfers', file);
    refreshLocalDownloads();
    setStatus('Verified guest video saved to Movies → Castcorder.', 'good');
    showToast('Saved to Castcorder.');
  } catch (error) {
    if (exportId) { try { window.RoomNative.abortExport(exportId); } catch { /* best effort cleanup */ } }
    setStatus(`Could not export received video: ${error.message}`, 'error');
  } finally { renderFiles(); }
}

function updateFileProgress(id, ratio) {
  const rows = [...document.querySelectorAll('.file-row')].filter((row) => row.dataset.fileId === id);
  for (const row of rows) {
    const fill = row.querySelector('.progress-fill');
    if (fill) fill.style.width = `${Math.max(0, Math.min(100, ratio * 100))}%`;
    const file = state.uploading.get(id)?.file;
    const meta = row.querySelector('.file-meta');
    if (meta && file) meta.textContent = `${formatBytes(Math.min(file.size, Math.round(file.size * ratio)))} of ${formatBytes(file.size)} sent · awaiting host verification`;
    else if (meta) {
      const transfer = state.receivedTransfers.find((entry) => entry.id === id);
      if (transfer) meta.textContent = `${transfer.ownerName} · ${formatBytes(Math.round(transfer.size * ratio))} of ${formatBytes(transfer.size)} received`;
    }
  }
}

async function shareInvite() {
  if (!state.invite) return;
  try {
    if (navigator.share) await navigator.share({ title: 'Castcorder room invite', text: state.invite });
    else if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(state.invite);
    else throw new Error('Clipboard access is not available.');
    showToast(navigator.share ? 'Invite shared.' : 'Invite copied.');
  } catch (error) {
    if (error.name !== 'AbortError') showToast(`Could not share invite: ${error.message}`);
  }
}

async function leaveRoom() {
  if (!state.roomReady || state.roomConnecting) return;
  state.roomConnecting = true;
  updateTakeControls();
  if (state.id === state.hostId && state.takeStatus === 'recording') {
    try { await callRoomAsync({ op: 'take', state: 'stop' }); } catch { /* local recording still needs to finish */ }
  }
  if (state.recording) await stopLocalRecording();
  for (const pc of state.pcs.values()) pc.close();
  state.pcs.clear(); state.peers.clear(); state.roomReady = false;
  state.mediaLinks.clear(); state.directPeers.clear();
  state.roomRoster.clear(); state.roomOnline = null; state.coordinatorOffline = false; state.pollBackoffMs = 750;
  state.hostSeenInRoster = false; state.hostOfflineNotice = false;
  for (const peerId of state.remoteCards.keys()) removeRemoteCard(peerId);
  releaseCamera();
  state.takeStatus = 'idle'; state.takeId = null; state.finishedTakeId = null;
  if (state.pollTimer) clearTimeout(state.pollTimer);
  try { await callRoomAsync({ op: 'leave' }); } catch { /* local cleanup still proceeds */ }
  state.id = null; state.hostId = null; state.roomId = null; state.invite = ''; state.localInterface = null; state.activeRoomProfileId = null;
  el.inviteBox.hidden = true; el.inviteInput.value = '';
  el.roomModeOnline.disabled = false; el.roomModeNearby.disabled = true;
  if (el.inviteLabel) el.inviteLabel.textContent = el.roomModeOnline.checked ? 'Share this invite with guests on any network' : 'Share this invite with nearby guests';
  updateRoomModeNote();
  document.getElementById('local-interface-note')?.remove();
  setConnection('Offline', 'offline');
  setStatus('You left the room. Your local recordings remain on this phone.', 'idle');
  state.roomConnecting = false;
  el.camera.disabled = state.capturePending;
  el.leave.hidden = true;
  setTakeStatus('idle', 'READY', idleTakeDetail());
  updateTakeControls();
  renderParticipants([], true); renderFiles(); renderRoomProfiles();
}

function boot() {
  const isRecording = () => Boolean(state.nativeSolo || state.recording || state.recordingStarting || state.takeStatus === 'recording');
  initializeCaptureSettings({
    isRecording,
    onInputsChanged: () => {
      if (!isRecording() && hasCaptureTracks(state.localStream)) void enableCamera(true);
    },
  });
  initializeRoomProfiles();
  initializeRecordingControls();
  initializeAppUpdates();
  try { el.name.value = localStorage.getItem('castcorder.name') || ''; } catch { /* no persistent name */ }
  el.host.addEventListener('click', () => void hostRoom());
  el.join.addEventListener('click', joinRoom);
  el.camera.addEventListener('click', () => {
    if (hasCaptureTracks(state.localStream)) void stopCamera();
    else void enableCamera();
  });
  window.castcorderStopCapture = stopCamera;
  window.castcorderNativeSoloChanged = nativeSoloChanged;
  let queuedPreview;
  let previewFrame;
  window.castcorderNativePreview = (jpeg, rotation, frontFacing) => {
    if (state.nativeSolo !== 'recording' || state.nativeSoloKind !== 'video' || document.hidden) return;
    queuedPreview = { jpeg, rotation, frontFacing };
    if (previewFrame) return;
    previewFrame = requestAnimationFrame(() => {
      previewFrame = 0;
      const frame = queuedPreview;
      queuedPreview = null;
      if (state.nativeSolo !== 'recording' || state.nativeSoloKind !== 'video' || document.hidden) return;
      const preview = el.nativePreview;
      const angle = `${frame.rotation}deg`;
      const mirror = frame.frontFacing ? '-1' : '1';
      if (preview.style.getPropertyValue('--preview-rotation') !== angle) preview.style.setProperty('--preview-rotation', angle);
      if (preview.style.getPropertyValue('--preview-mirror') !== mirror) preview.style.setProperty('--preview-mirror', mirror);
      preview.src = `data:image/jpeg;base64,${frame.jpeg}`;
      preview.hidden = false;
    });
  };
  window.castcorderPictureInPictureChanged = (active) => {
    document.documentElement.toggleAttribute('data-android-pip', active);
  };
  window.castcorderPlaybackUnavailable = () => showToast('Android could not open this Castcorder recording.');
  window.castcorderPictureInPictureUnavailable = () => showToast('Picture-in-picture is unavailable.');
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') { refreshLocalDownloads(); renderFiles(); }
  });
  el.take.addEventListener('click', toggleTake);
  el.audioTake.addEventListener('click', toggleAudio);
  el.leave.addEventListener('click', leaveRoom);
  el.copy.addEventListener('click', shareInvite);
  el.roomModeOnline.addEventListener('change', updateRoomModeNote);
  el.roomModeNearby.addEventListener('change', updateRoomModeNote);
  el.name.addEventListener('change', rememberName);
  el.inviteInput.addEventListener('keydown', (event) => { if (event.key === 'Enter') joinRoom(); });
  window.addEventListener('beforeunload', () => {
    if (state.pollTimer) clearTimeout(state.pollTimer);
    for (const pc of state.pcs.values()) pc.close();
    window.RoomNative?.setBackgroundCapture?.(false);
  });
  refreshLocalDownloads();
  renderFiles();
  const running = window.RoomNative?.nativeSoloStatus?.();
  if (running && running !== 'idle') {
    nativeSoloChanged(running, '', 0, '', window.RoomNative?.nativeSoloKind?.() || 'video');
  } else {
    setTakeStatus('idle', 'READY', idleTakeDetail());
  }
  updateTakeControls();
  updateRoomModeNote();
  if (!window.RoomNative) {
    setStatus('Preview mode: open this page inside the Castcorder Android app to host or join a room.', 'warn');
  }
}

boot();

