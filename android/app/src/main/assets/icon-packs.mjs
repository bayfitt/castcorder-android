const ICON_ROLES = Object.freeze([
  'alert', 'back', 'castcorder-fruit', 'check', 'copy', 'eye', 'folder', 'people',
  'plus', 'radio', 'receive', 'right', 'save', 'camera', 'settings', 'play',
  'stop', 'delete', 'leave', 'pip',
]);

const BUILTIN_PACKS = Object.freeze({
  fruit: { name: 'Harbor Fruit', directory: 'fruit' },
  'fluent-3d': { name: 'Microsoft Fluent 3D', directory: 'fluent-3d' },
  '3dicons': { name: '3dicons', directory: 'three-d-icons' },
});

const FRUIT_ALIASES = Object.freeze({
  camera: 'eye', settings: 'folder', play: 'right', stop: 'alert',
  delete: 'alert', leave: 'back', pip: 'people',
});

const DB_NAME = 'castcorder-icon-packs-v1';
const DB_VERSION = 1;
const STORE_NAME = 'packs';
const SELECTED_PACK_KEY = 'castcorder.icon-pack';
const MAX_ARCHIVE_BYTES = 24 * 1024 * 1024;
const MAX_EXPANDED_BYTES = 24 * 1024 * 1024;
const MAX_ICON_BYTES = 2 * 1024 * 1024;
const MAX_ENTRIES = 200;
const MAX_ICON_DIMENSION = 2048;
const MAX_ICON_PIXELS = 4 * 1024 * 1024;
const ROLE_SET = new Set(ICON_ROLES);
const MODULE_URL = import.meta.url;

const ROLE_LABELS = Object.freeze({
  alert: 'Alert', back: 'Back', 'castcorder-fruit': 'Castcorder', check: 'Complete',
  copy: 'Copy', eye: 'Camera', folder: 'Files', people: 'People', plus: 'Add',
  radio: 'Connecting', receive: 'Receive', right: 'Continue', save: 'Save',
  camera: 'Camera', settings: 'Settings', play: 'Play', stop: 'Stop',
  delete: 'Delete', leave: 'Leave', pip: 'Picture in picture',
});

let initializePromise = null;
let dbPromise = null;
const localAssetChecks = new Map();
const packObjectUrls = new Map();

function moduleAsset(path) {
  return new URL(path, MODULE_URL).href;
}

function requestAsPromise(request, transaction) {
  return new Promise((resolve, reject) => {
    let requestFinished = false;
    let result;
    request.onsuccess = () => {
      result = request.result;
      requestFinished = true;
      if (!transaction) resolve(result);
    };
    request.onerror = () => reject(request.error || new Error('Icon pack storage failed.'));
    if (transaction) {
      transaction.oncomplete = () => requestFinished
        ? resolve(result)
        : reject(new Error('Icon pack storage ended before its request completed.'));
      transaction.onabort = () => reject(transaction.error || new Error('Icon pack storage was interrupted.'));
      transaction.onerror = () => reject(transaction.error || new Error('Icon pack storage failed.'));
    }
  });
}

function openPackDatabase() {
  if (dbPromise) return dbPromise;
  dbPromise = new Promise((resolve, reject) => {
    if (!('indexedDB' in globalThis)) {
      reject(new Error('This WebView does not support saved icon packs.'));
      return;
    }
    const request = indexedDB.open(DB_NAME, DB_VERSION);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(STORE_NAME)) db.createObjectStore(STORE_NAME, { keyPath: 'id' });
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error || new Error('Could not open icon pack storage.'));
    request.onblocked = () => reject(new Error('Icon pack storage is busy. Close another Castcorder tab and try again.'));
  });
  return dbPromise;
}

async function getSavedPacks() {
  const db = await openPackDatabase();
  const transaction = db.transaction(STORE_NAME, 'readonly');
  return requestAsPromise(transaction.objectStore(STORE_NAME).getAll(), transaction);
}

async function savePack(pack) {
  const db = await openPackDatabase();
  const transaction = db.transaction(STORE_NAME, 'readwrite');
  await requestAsPromise(transaction.objectStore(STORE_NAME).put(pack), transaction);
}

function displayStatus(status, message, state = 'info') {
  if (!status) return;
  status.textContent = message;
  status.dataset.state = state;
  status.hidden = false;
}

function clearStatus(status) {
  if (!status) return;
  status.textContent = '';
  status.hidden = true;
  delete status.dataset.state;
}

function setPackSelection(id) {
  try { localStorage.setItem(SELECTED_PACK_KEY, id); } catch { /* WebView storage may be disabled. */ }
}

function getPackSelection() {
  try { return localStorage.getItem(SELECTED_PACK_KEY) || 'fruit'; }
  catch { return 'fruit'; }
}

function safeObjectUrl(packId, role, blob) {
  let urls = packObjectUrls.get(packId);
  if (!urls) {
    urls = new Map();
    packObjectUrls.set(packId, urls);
  }
  if (!urls.has(role)) urls.set(role, URL.createObjectURL(blob));
  return urls.get(role);
}

function imageExists(url) {
  if (localAssetChecks.has(url)) return localAssetChecks.get(url);
  const result = new Promise((resolve) => {
    const image = new Image();
    const timeout = setTimeout(() => resolve(false), 5000);
    image.onload = () => { clearTimeout(timeout); resolve(image.naturalWidth > 0 && image.naturalHeight > 0); };
    image.onerror = () => { clearTimeout(timeout); resolve(false); };
    image.src = url;
  });
  localAssetChecks.set(url, result);
  return result;
}

function fruitRole(role) {
  return FRUIT_ALIASES[role] || role;
}

function fruitUrl(role) {
  return moduleAsset(`./fruit/${fruitRole(role)}.png`);
}

function setIconVariables(urls) {
  const root = document.documentElement;
  for (const role of ICON_ROLES) {
    const url = urls[role] || fruitUrl(role);
    root.style.setProperty(`--cc-icon-${role}`, `url("${url}")`);
  }
  for (const image of document.querySelectorAll('.brand-mark img, .panel-mark')) {
    if (!image.dataset.iconRole) {
      const source = image.getAttribute('src') || '';
      const filename = source.split(/[?#]/, 1)[0].split('/').pop() || '';
      image.dataset.iconRole = filename.replace(/\.png$/i, '').toLowerCase();
    }
    const role = image.dataset.iconRole;
    if (ROLE_SET.has(role)) image.src = urls[role] || fruitUrl(role);
  }
}

async function builtinIconUrls(id) {
  const pack = BUILTIN_PACKS[id] || BUILTIN_PACKS.fruit;
  const urls = {};
  let fallbackCount = 0;
  for (const role of ICON_ROLES) {
    if (id === 'fruit') {
      urls[role] = fruitUrl(role);
      continue;
    }
    const candidate = moduleAsset(`./${pack.directory}/${role}.png`);
    if (await imageExists(candidate)) urls[role] = candidate;
    else {
      urls[role] = fruitUrl(role);
      fallbackCount += 1;
    }
  }
  return { urls, fallbackCount };
}

async function customIconUrls(pack) {
  const urls = {};
  let fallbackCount = 0;
  for (const role of ICON_ROLES) {
    const blob = pack.roles?.[role];
    if (blob instanceof Blob) urls[role] = safeObjectUrl(pack.id, role, blob);
    else {
      urls[role] = fruitUrl(role);
      fallbackCount += 1;
    }
  }
  return { urls, fallbackCount };
}

function addCustomPackOptions(selector, packs) {
  for (const option of selector.querySelectorAll('option[data-user-icon-pack="true"]')) option.remove();
  for (const pack of packs) {
    const option = document.createElement('option');
    option.value = pack.id;
    option.textContent = pack.name;
    option.dataset.userIconPack = 'true';
    selector.append(option);
  }
}

async function selectPack(id, { selector, status, packs }) {
  const builtin = BUILTIN_PACKS[id];
  const custom = packs.find((pack) => pack.id === id);
  const chosenId = builtin ? id : custom ? id : 'fruit';
  const result = custom
    ? await customIconUrls(custom)
    : await builtinIconUrls(chosenId);
  setIconVariables(result.urls);
  if (selector) selector.value = chosenId;
  setPackSelection(chosenId);
  if (status) {
    const name = custom?.name || BUILTIN_PACKS[chosenId].name;
    if (result.fallbackCount) {
      displayStatus(status, `Using ${name}. ${result.fallbackCount} icon${result.fallbackCount === 1 ? '' : 's'} use Harbor Fruit artwork because this pack does not include them.`, 'info');
    } else {
      clearStatus(status);
    }
  }
}

function inferButtonIcon(button) {
  if (ROLE_SET.has(button.dataset.icon)) return button.dataset.icon;
  const authoredRole = button.dataset.iconAuto === 'true' ? '' : button.dataset.iconRole;
  if (ROLE_SET.has(authoredRole)) return authoredRole;
  const id = button.id;
  if (id === 'take-control') return button.dataset.state === 'stop' ? 'stop' : 'save';
  if (id === 'host-room') return 'plus';
  if (id === 'camera-toggle') return 'camera';
  if (id === 'join-room') return 'right';
  if (id === 'copy-invite') return 'copy';
  if (id === 'leave-room') return 'leave';
  if (id === 'add-icon-pack') return 'plus';
  if (id === 'open-settings') return 'settings';
  if (id === 'close-settings' || id === 'cancel-delete-recording') return 'back';
  if (id === 'open-camera-settings') return 'settings';
  if (id === 'close-camera-settings') return 'back';
  if (id === 'confirm-delete-recording') return 'delete';
  if (button.classList.contains('video-stage__back')) return 'back';
  if (button.classList.contains('video-stage__pip')) return 'pip';
  const text = `${button.getAttribute('aria-label') || ''} ${button.title || ''} ${button.textContent || ''}`.trim().toLowerCase();
  if (/\b(delete|remove)\b/.test(text)) return 'delete';
  if (/\b(settings|preferences)\b/.test(text)) return 'settings';
  if (/\b(camera|microphone|mic)\b/.test(text)) return 'camera';
  if (/\b(play|playback)\b/.test(text)) return 'play';
  if (/\b(stop|stopping)\b/.test(text)) return 'stop';
  if (/\b(back|cancel|done|close)\b/.test(text)) return 'back';
  if (/\b(leave|exit)\b/.test(text)) return 'leave';
  if (/\b(copy)\b/.test(text)) return 'copy';
  if (/\b(add|host|create)\b/.test(text)) return 'plus';
  if (/\b(join|continue|next)\b/.test(text)) return 'right';
  if (/\b(sending|receiving|uploading|downloading)\b/.test(text)) return 'radio';
  if (/\b(send|upload|receive)\b/.test(text)) return 'receive';
  if (/\b(saved|sent|verified|complete|done)\b/.test(text)) return 'check';
  if (/\b(save|export|download)\b/.test(text)) return 'save';
  if (/\b(partial|error|failed)\b/.test(text)) return 'alert';
  if (/\b(record|take)\b/.test(text)) return 'save';
  if (button.classList.contains('file-action')) return 'save';
  return 'radio';
}

function addAccessibleName(button, iconRole) {
  if (button.textContent.trim() || button.getAttribute('aria-label') || button.title) return;
  button.setAttribute('aria-label', ROLE_LABELS[iconRole] || 'Action');
}

function decorateButtons(root = document) {
  for (const button of root.querySelectorAll?.('button') || []) {
    const role = inferButtonIcon(button);
    button.dataset.iconRole = role;
    button.dataset.iconAuto = 'true';
    addAccessibleName(button, role);
  }
}

function installDynamicButtonIcons() {
  decorateButtons();
  const observer = new MutationObserver((mutations) => {
    let shouldScan = false;
    for (const mutation of mutations) {
      if (mutation.type === 'attributes') {
        if (mutation.target instanceof HTMLButtonElement) shouldScan = true;
      } else if (mutation.type === 'characterData') {
        if (mutation.target.parentElement?.closest('button')) shouldScan = true;
      } else if (mutation.type === 'childList') {
        if (mutation.target instanceof HTMLButtonElement || mutation.addedNodes.length) shouldScan = true;
      }
    }
    if (shouldScan) decorateButtons();
  });
  observer.observe(document.documentElement, {
    subtree: true,
    childList: true,
    characterData: true,
    attributes: true,
    attributeFilter: ['class', 'data-icon', 'data-state', 'aria-label', 'title'],
  });
  return observer;
}

function readU16(view, offset) {
  if (offset < 0 || offset + 2 > view.byteLength) throw new Error('The ZIP archive is truncated.');
  return view.getUint16(offset, true);
}

function readU32(view, offset) {
  if (offset < 0 || offset + 4 > view.byteLength) throw new Error('The ZIP archive is truncated.');
  return view.getUint32(offset, true);
}

function findEndRecord(view) {
  const bytes = view.byteLength;
  if (bytes < 22) throw new Error('This file is not a readable ZIP archive.');
  const start = Math.max(0, bytes - 22 - 0xffff);
  for (let offset = bytes - 22; offset >= start; offset -= 1) {
    if (readU32(view, offset) !== 0x06054b50) continue;
    const commentLength = readU16(view, offset + 20);
    if (offset + 22 + commentLength <= bytes) return offset;
  }
  throw new Error('This file is not a readable ZIP archive.');
}

function decodeZipName(bytes, utf8) {
  try {
    return new TextDecoder(utf8 ? 'utf-8' : 'utf-8', { fatal: true }).decode(bytes);
  } catch {
    throw new Error('The ZIP archive contains a filename that is not valid UTF-8.');
  }
}

function validateZipPath(path) {
  if (!path || path.startsWith('/') || path.includes('\\') || /^[a-z]:/i.test(path)) {
    throw new Error('The ZIP archive contains an unsafe file path.');
  }
  const parts = path.split('/');
  if (parts.includes('..') || parts.includes('.')) throw new Error('The ZIP archive contains an unsafe file path.');
  return parts;
}

function findIconRole(path) {
  const name = path.split('/').pop().toLowerCase();
  const match = /^([a-z0-9-]+)\.(png|webp)$/.exec(name);
  return match && ROLE_SET.has(match[1]) ? { role: match[1], extension: match[2] } : null;
}

async function inflateRaw(bytes) {
  if (typeof DecompressionStream !== 'function') {
    throw new Error('This WebView cannot unpack deflated ZIP files. Try a ZIP saved with standard DEFLATE compression.');
  }
  let stream;
  try { stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream('deflate-raw')); }
  catch { throw new Error('This ZIP compression method is not supported by the WebView.'); }
  const reader = stream.getReader();
  const chunks = [];
  let size = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > MAX_ICON_BYTES) {
        await reader.cancel();
        throw new Error('An unpacked icon is larger than 2 MiB.');
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const output = new Uint8Array(size);
  let offset = 0;
  for (const chunk of chunks) { output.set(chunk, offset); offset += chunk.byteLength; }
  return output;
}

function crc32(bytes) {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit += 1) crc = (crc >>> 1) ^ ((crc & 1) ? 0xedb88320 : 0);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function pngDimensions(bytes) {
  const signature = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  if (bytes.length < 24 || !signature.every((byte, index) => bytes[index] === byte)) return null;
  if (String.fromCharCode(...bytes.subarray(12, 16)) !== 'IHDR') return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return { width: view.getUint32(16, false), height: view.getUint32(20, false), mime: 'image/png' };
}

function webpDimensions(bytes) {
  if (bytes.length < 30 || String.fromCharCode(...bytes.subarray(0, 4)) !== 'RIFF'
    || String.fromCharCode(...bytes.subarray(8, 12)) !== 'WEBP') return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const declaredLength = readU32(view, 4) + 8;
  if (declaredLength > bytes.length || declaredLength < 12) return null;
  for (let offset = 12; offset + 8 <= declaredLength;) {
    const chunkName = String.fromCharCode(...bytes.subarray(offset, offset + 4));
    const chunkLength = readU32(view, offset + 4);
    const payload = offset + 8;
    if (payload + chunkLength > declaredLength) return null;
    if (chunkName === 'VP8X' && chunkLength >= 10) {
      const width = 1 + bytes[payload + 4] + (bytes[payload + 5] << 8) + (bytes[payload + 6] << 16);
      const height = 1 + bytes[payload + 7] + (bytes[payload + 8] << 8) + (bytes[payload + 9] << 16);
      return { width, height, mime: 'image/webp' };
    }
    if (chunkName === 'VP8L' && chunkLength >= 5 && bytes[payload] === 0x2f) {
      const width = 1 + ((bytes[payload + 1] & 0x3f) | ((bytes[payload + 2] & 0x0f) << 6));
      const height = 1 + (((bytes[payload + 2] >> 4) & 0x0f) | (bytes[payload + 3] << 4) | ((bytes[payload + 4] & 0x03) << 12));
      return { width, height, mime: 'image/webp' };
    }
    if (chunkName === 'VP8 ' && chunkLength >= 10
      && bytes[payload + 3] === 0x9d && bytes[payload + 4] === 0x01 && bytes[payload + 5] === 0x2a) {
      const width = (bytes[payload + 6] | (bytes[payload + 7] << 8)) & 0x3fff;
      const height = (bytes[payload + 8] | (bytes[payload + 9] << 8)) & 0x3fff;
      return { width, height, mime: 'image/webp' };
    }
    offset = payload + chunkLength + (chunkLength & 1);
  }
  return null;
}

async function decodeAndValidateIcon(bytes, extension, role) {
  const dimensions = extension === 'png' ? pngDimensions(bytes) : webpDimensions(bytes);
  if (!dimensions) throw new Error(`${role}.${extension} is not a valid ${extension.toUpperCase()} image.`);
  if (dimensions.mime !== `image/${extension}`) throw new Error(`${role}.${extension} does not match its image type.`);
  if (!dimensions.width || !dimensions.height || dimensions.width > MAX_ICON_DIMENSION
    || dimensions.height > MAX_ICON_DIMENSION || dimensions.width * dimensions.height > MAX_ICON_PIXELS) {
    throw new Error(`${role}.${extension} exceeds the ${MAX_ICON_DIMENSION}px or 4 megapixel image limit.`);
  }
  const blob = new Blob([bytes], { type: dimensions.mime });
  if (typeof createImageBitmap === 'function') {
    let bitmap;
    try { bitmap = await createImageBitmap(blob); }
    catch { throw new Error(`${role}.${extension} could not be decoded as an image.`); }
    const decoded = bitmap.width === dimensions.width && bitmap.height === dimensions.height;
    bitmap.close?.();
    if (!decoded) throw new Error(`${role}.${extension} has inconsistent image dimensions.`);
  } else {
    const url = URL.createObjectURL(blob);
    try {
      await new Promise((resolve, reject) => {
        const image = new Image();
        image.onload = () => image.naturalWidth === dimensions.width && image.naturalHeight === dimensions.height
          ? resolve() : reject(new Error('The decoded image dimensions do not match its header.'));
        image.onerror = () => reject(new Error('The browser could not decode the image.'));
        image.src = url;
      });
    } catch {
      throw new Error(`${role}.${extension} could not be decoded as an image.`);
    } finally {
      URL.revokeObjectURL(url);
    }
  }
  return blob;
}

async function extractIconRole(bytes, view, centralEntry, centralDirectoryOffset) {
  const localOffset = centralEntry.localOffset;
  if (localOffset + 30 > centralDirectoryOffset || readU32(view, localOffset) !== 0x04034b50) {
    throw new Error('The ZIP archive has a broken icon file header.');
  }
  const localFlags = readU16(view, localOffset + 6);
  const localMethod = readU16(view, localOffset + 8);
  const localNameLength = readU16(view, localOffset + 26);
  const localExtraLength = readU16(view, localOffset + 28);
  if ((localFlags & 1) || localMethod !== centralEntry.method) throw new Error('Encrypted or inconsistent ZIP entries are not supported.');
  const localNameStart = localOffset + 30;
  const localNameEnd = localNameStart + localNameLength;
  const dataStart = localNameEnd + localExtraLength;
  const dataEnd = dataStart + centralEntry.compressedSize;
  if (dataEnd > centralDirectoryOffset || dataEnd > bytes.length) throw new Error('The ZIP archive has a truncated icon file.');
  const localName = decodeZipName(bytes.subarray(localNameStart, localNameEnd), Boolean(localFlags & 0x0800));
  if (localName !== centralEntry.path) throw new Error('The ZIP archive has inconsistent file names.');
  const compressed = bytes.subarray(dataStart, dataEnd);
  let imageBytes;
  if (centralEntry.method === 0) {
    if (compressed.byteLength !== centralEntry.uncompressedSize) throw new Error('A stored ZIP entry has inconsistent length.');
    imageBytes = compressed.slice();
  } else if (centralEntry.method === 8) imageBytes = await inflateRaw(compressed);
  else throw new Error('Only stored and DEFLATE compressed ZIP files are supported.');
  if (imageBytes.byteLength !== centralEntry.uncompressedSize) throw new Error('The ZIP archive has an inconsistent unpacked file size.');
  if (crc32(imageBytes) !== centralEntry.crc) throw new Error('The ZIP archive failed its image integrity check.');
  return decodeAndValidateIcon(imageBytes, centralEntry.extension, centralEntry.role);
}

async function parseIconArchive(file) {
  if (file.size > MAX_ARCHIVE_BYTES) throw new Error('Choose a ZIP smaller than 24 MiB.');
  const bytes = new Uint8Array(await file.arrayBuffer());
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const endOffset = findEndRecord(view);
  const diskNumber = readU16(view, endOffset + 4);
  const centralDisk = readU16(view, endOffset + 6);
  const diskEntries = readU16(view, endOffset + 8);
  const entryCount = readU16(view, endOffset + 10);
  const centralSize = readU32(view, endOffset + 12);
  const centralOffset = readU32(view, endOffset + 16);
  if (diskNumber || centralDisk || diskEntries !== entryCount) throw new Error('Multi-part ZIP archives are not supported.');
  if (entryCount === 0xffff || centralOffset === 0xffffffff || centralSize === 0xffffffff) {
    throw new Error('ZIP64 archives are not supported.');
  }
  if (entryCount > MAX_ENTRIES || centralOffset + centralSize > endOffset) throw new Error('The ZIP archive directory is invalid or too large.');

  const entries = [];
  let cursor = centralOffset;
  let expandedTotal = 0;
  for (let index = 0; index < entryCount; index += 1) {
    if (readU32(view, cursor) !== 0x02014b50 || cursor + 46 > centralOffset + centralSize) {
      throw new Error('The ZIP archive contains an invalid directory entry.');
    }
    const flags = readU16(view, cursor + 8);
    const method = readU16(view, cursor + 10);
    const crc = readU32(view, cursor + 16);
    const compressedSize = readU32(view, cursor + 20);
    const uncompressedSize = readU32(view, cursor + 24);
    const nameLength = readU16(view, cursor + 28);
    const extraLength = readU16(view, cursor + 30);
    const commentLength = readU16(view, cursor + 32);
    const localOffset = readU32(view, cursor + 42);
    const nameStart = cursor + 46;
    const nameEnd = nameStart + nameLength;
    const next = nameEnd + extraLength + commentLength;
    if (next > centralOffset + centralSize || nameEnd > bytes.length) throw new Error('The ZIP archive directory is truncated.');
    const path = decodeZipName(bytes.subarray(nameStart, nameEnd), Boolean(flags & 0x0800));
    const parts = validateZipPath(path);
    expandedTotal += uncompressedSize;
    if (expandedTotal > MAX_EXPANDED_BYTES) throw new Error('The ZIP expands beyond the 24 MiB limit.');
    if (!(parts[parts.length - 1] === '' || path.endsWith('/'))) {
      const icon = findIconRole(path);
      if (icon) {
        if (uncompressedSize > MAX_ICON_BYTES) throw new Error(`${icon.role}.${icon.extension} is larger than 2 MiB.`);
        if (flags & 1) throw new Error('Password-protected ZIP files are not supported.');
        if (![0, 8].includes(method)) throw new Error('Only stored and DEFLATE compressed ZIP files are supported.');
        entries.push({ ...icon, path, flags, method, crc, compressedSize, uncompressedSize, localOffset });
      }
    }
    cursor = next;
  }
  if (cursor !== centralOffset + centralSize) throw new Error('The ZIP archive directory size does not match its entries.');
  if (!entries.length) throw new Error('The ZIP must contain at least one named PNG or WebP icon.');
  const roles = Object.create(null);
  for (const entry of entries) {
    if (roles[entry.role]) throw new Error(`The ZIP contains more than one ${entry.role} icon. Keep only one file for each icon name.`);
    roles[entry.role] = await extractIconRole(bytes, view, entry, centralOffset);
  }
  return roles;
}

function cleanPackName(filename) {
  const raw = String(filename || '').replace(/\.zip$/i, '').split(/[\\/]/).pop();
  const clean = raw.replace(/[\x00-\x1f\x7f]/g, '').trim().slice(0, 48);
  return clean || 'Imported icon pack';
}

function makePackId() {
  if (globalThis.crypto?.randomUUID) return `user-${crypto.randomUUID()}`;
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return `user-${[...bytes].map((value) => value.toString(16).padStart(2, '0')).join('')}`;
}

async function importPack(file, controls) {
  const { selector, fileInput, addButton, status, packs } = controls;
  if (!file) return;
  if (file.size === 0) {
    displayStatus(status, 'Choose a ZIP file that contains PNG or WebP icons.', 'error');
    return;
  }
  if (addButton) addButton.disabled = true;
  displayStatus(status, 'Checking the ZIP and validating its local icon files…', 'info');
  try {
    const roles = await parseIconArchive(file);
    const pack = { id: makePackId(), name: cleanPackName(file.name), addedAt: Date.now(), roles };
    await savePack(pack);
    packs.push(pack);
    addCustomPackOptions(selector, packs);
    selector.value = pack.id;
    await selectPack(pack.id, controls);
    const count = Object.keys(roles).length;
    displayStatus(status, `Imported ${pack.name} with ${count} validated icon${count === 1 ? '' : 's'}. Missing roles use Harbor Fruit artwork.`, 'success');
  } catch (error) {
    displayStatus(status, `Could not import ${cleanPackName(file.name)}: ${error?.message || 'The ZIP could not be read.'}`, 'error');
  } finally {
    if (addButton) addButton.disabled = false;
    if (fileInput) fileInput.value = '';
  }
}

async function initializeIconPacksOnce() {
  const selector = document.getElementById('icon-pack-selector');
  const addButton = document.getElementById('add-icon-pack');
  const fileInput = document.getElementById('icon-pack-file');
  const status = document.getElementById('icon-pack-status');
  const controls = { selector, addButton, fileInput, status, packs: [] };
  if (!selector) {
    setIconVariables(Object.fromEntries(ICON_ROLES.map((role) => [role, fruitUrl(role)])));
    installDynamicButtonIcons();
    return { destroy() {} };
  }

  installDynamicButtonIcons();
  let storedPacks = [];
  try {
    storedPacks = (await getSavedPacks()).filter((pack) => pack?.id && pack?.roles && pack.id.startsWith('user-'));
  } catch (error) {
    displayStatus(status, `Saved icon packs are unavailable: ${error?.message || 'storage could not be opened.'}`, 'error');
  }
  controls.packs = storedPacks;
  addCustomPackOptions(selector, storedPacks);
  selector.addEventListener('change', () => {
    void selectPack(selector.value, controls).catch((error) => {
      displayStatus(status, `Could not apply that icon pack: ${error?.message || 'an icon could not be loaded.'}`, 'error');
    });
  });
  if (addButton && fileInput) {
    addButton.addEventListener('click', () => fileInput.click());
    fileInput.addEventListener('change', () => void importPack(fileInput.files?.[0], controls));
  }
  let selectedId = getPackSelection();
  if (!BUILTIN_PACKS[selectedId] && !storedPacks.some((pack) => pack.id === selectedId)) selectedId = 'fruit';
  selector.value = selectedId;
  try { await selectPack(selectedId, controls); }
  catch (error) {
    await selectPack('fruit', controls);
    displayStatus(status, `Using Harbor Fruit. The saved icon pack could not be loaded: ${error?.message || 'unknown error.'}`, 'error');
  }
  return { destroy() {} };
}

/** Initialize local icon pack selection, persistence, ZIP import, and button glyphs. */
export function initializeIconPacks() {
  if (!initializePromise) initializePromise = initializeIconPacksOnce();
  return initializePromise;
}

export { BUILTIN_PACKS, ICON_ROLES };

if (typeof document !== 'undefined') {
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', () => { void initializeIconPacks(); }, { once: true });
  } else {
    void initializeIconPacks();
  }
}
