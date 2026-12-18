// SPDX-License-Identifier: 0BSD

export function initializeAppUpdates() {
  const bridge = window.UpdateNative;
  if (!bridge) return;
  const section = document.getElementById('updates-section');
  const check = document.getElementById('check-updates');
  const getUpdate = document.getElementById('get-update');
  const status = document.getElementById('update-status');
  let requestId = '';
  let releaseUrl = '';
  let sequence = 0;

  function showResult(result) {
    requestId = '';
    check.disabled = false;
    releaseUrl = result.state === 'available' ? result.releaseUrl : '';
    getUpdate.hidden = !releaseUrl;
    if (releaseUrl) status.textContent = `Castcorder ${result.versionName} is available.`;
    else if (result.state === 'current') status.textContent = 'Castcorder is up to date.';
    else status.textContent = 'Could not check GitHub for updates. Try again.';
  }

  window.castcorderUpdates = {
    onCheckResult(id, result) {
      if (requestId && id === requestId && result) showResult(result);
    },
    onReleaseOpenResult(opened) {
      if (!opened) status.textContent = 'Could not open GitHub in a browser.';
    },
  };

  check.addEventListener('click', () => {
    requestId = `${Date.now()}-${++sequence}`;
    check.disabled = true;
    getUpdate.hidden = true;
    status.textContent = 'Checking GitHub for updates…';
    try {
      bridge.checkForUpdates(requestId);
    } catch {
      showResult({ state: 'error' });
      return;
    }
    bridge.requestNotificationPermission?.();
  });
  getUpdate.addEventListener('click', () => {
    if (releaseUrl) bridge.openRelease(releaseUrl);
  });
  section.hidden = false;
}
