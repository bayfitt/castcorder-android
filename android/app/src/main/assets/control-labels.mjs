// SPDX-License-Identifier: 0BSD

const STORAGE_KEY = 'castcorder.controlLabels';

export function actionLabel(text, document = globalThis.document) {
  const label = document.createElement('span');
  label.className = 'control-label';
  label.textContent = text;
  return label;
}

export function initializeActionLabels(document = globalThis.document, browser = globalThis.window) {
  const preference = document.getElementById('show-control-labels');
  if (!preference) return;

  try {
    preference.checked = browser.localStorage.getItem(STORAGE_KEY) !== 'off';
  } catch {
    preference.checked = true;
  }

  function applyPreference() {
    document.body.dataset.controlLabels = preference.checked ? 'on' : 'off';
    try {
      browser.RoomNative?.setControlLabelsVisible?.(preference.checked);
    } catch {
      // The WebView setting works independently of the native playback surface.
    }
  }

  preference.addEventListener('change', () => {
    applyPreference();
    try {
      browser.localStorage.setItem(STORAGE_KEY, document.body.dataset.controlLabels);
    } catch {
      // Keep the current choice for this page if storage is unavailable.
    }
  });
  applyPreference();
}
