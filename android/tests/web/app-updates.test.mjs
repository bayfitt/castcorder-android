// SPDX-License-Identifier: 0BSD

import test from 'node:test';
import assert from 'node:assert/strict';
import { initializeAppUpdates } from '../../app/src/main/assets/app-updates.mjs';

test('manual updater waits for the current request and opens the offered release', () => {
  const elements = new Map();
  const ids = [];
  const visited = [];
  let permissionRequests = 0;
  globalThis.document = {
    getElementById(id) {
      if (!elements.has(id)) elements.set(id, new EventTarget());
      return elements.get(id);
    },
  };
  globalThis.window = {
    UpdateNative: {
      checkForUpdates: id => ids.push(id),
      requestNotificationPermission: () => { permissionRequests++; },
      openRelease: url => visited.push(url),
    },
  };

  initializeAppUpdates();
  const check = elements.get('check-updates');
  const update = elements.get('get-update');
  const status = elements.get('update-status');
  const result = (id, response) => window.castcorderUpdates.onCheckResult(id, response);
  check.dispatchEvent(new Event('click'));
  assert.equal(check.disabled, true);
  assert.equal(permissionRequests, 1);
  result('old-request', { state: 'current' });
  assert.equal(check.disabled, true);
  result(ids[0], { state: 'current' });
  assert.equal(check.disabled, false);
  assert.equal(update.hidden, true);
  assert.match(status.textContent, /up to date/i);

  check.dispatchEvent(new Event('click'));
  const releaseUrl = 'https://github.com/bayfitt/castcorder-releases/releases/tag/android-lab.22';
  result(ids[1], { state: 'available', versionName: '0.1.5-phone-lab.22', releaseUrl });
  assert.equal(update.hidden, false);
  assert.match(status.textContent, /0\.1\.5-phone-lab\.22/);
  update.dispatchEvent(new Event('click'));
  assert.deepEqual(visited, [releaseUrl]);

  check.dispatchEvent(new Event('click'));
  result(ids[2], { state: 'error' });
  assert.equal(check.disabled, false);
  assert.equal(update.hidden, true);
  assert.match(status.textContent, /Could not check/);
});
