export function mountGitHubUpdateEntry({
  documentRef = globalThis.document,
  windowRef = globalThis.window,
  nativeBridge = globalThis.RoomNative,
} = {}) {
  if (!documentRef) return false;

  const versionLabel = documentRef.getElementById('installed-app-version');
  const releaseButton = documentRef.getElementById('open-github-releases');
  const status = documentRef.getElementById('app-update-status');
  if (!versionLabel || !releaseButton || !status) return false;

  try {
    const version = nativeBridge?.getInstalledVersionName?.();
    versionLabel.textContent = typeof version === 'string' && version.trim() ? version.trim() : 'Unavailable';
  } catch {
    versionLabel.textContent = 'Unavailable';
  }

  if (typeof nativeBridge?.openGitHubReleases !== 'function') {
    releaseButton.disabled = true;
    status.textContent = 'GitHub release updates are available in the Android app.';
    return true;
  }

  if (windowRef) {
    windowRef.castcorderGitHubReleaseUnavailable = () => {
      status.textContent = 'Could not open GitHub releases. Check that a browser is available and try again.';
    };
  }

  releaseButton.addEventListener('click', () => {
    const releaseUrl = releaseButton.dataset.releaseUrl || '';
    try {
      if (!nativeBridge.openGitHubReleases(releaseUrl)) {
        status.textContent = 'Could not open the configured GitHub release page.';
        return;
      }
      status.textContent = 'Opening GitHub releases in your browser. Download the APK and open it to update Castcorder.';
    } catch {
      status.textContent = 'Could not open GitHub releases. Check that a browser is available and try again.';
    }
  });
  return true;
}

if (typeof document !== 'undefined') mountGitHubUpdateEntry();
