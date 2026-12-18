import { actionLabel } from './control-labels.mjs';

const STAGE_ID = 'video-stage';
const HISTORY_MARKER = '__castcorderVideoStage';

function cameraLabel(card) {
  return card.querySelector('.video-caption span:last-child')?.textContent?.trim()
    || (card.dataset.peer ? `Camera ${card.dataset.peer}` : 'Camera');
}

function cardSelector(scope) {
  return [...scope.querySelectorAll('.video-card')];
}

/** Attach an accessible focus stage to Castcorder's existing camera cards. */
export function installVideoStage(root = document) {
  const grid = root.querySelector('#video-grid');
  if (!grid || grid.dataset.videoStageReady === 'true') return () => {};
  grid.dataset.videoStageReady = 'true';

  const stage = document.createElement('section');
  stage.id = STAGE_ID;
  stage.className = 'video-stage';
  stage.hidden = true;
  stage.setAttribute('role', 'dialog');
  stage.setAttribute('aria-modal', 'true');

  const header = document.createElement('header');
  header.className = 'video-stage__header';
  const back = document.createElement('button');
  back.type = 'button';
  back.className = 'icon-button video-stage__back';
  back.dataset.icon = 'back';
  back.setAttribute('aria-label', 'Back to camera grid');
  back.append(actionLabel('Back to cameras'));

  const pictureInPicture = document.createElement('button');
  pictureInPicture.type = 'button';
  pictureInPicture.className = 'icon-button video-stage__pip';
  pictureInPicture.dataset.icon = 'pip';
  pictureInPicture.setAttribute('aria-label', 'Picture in picture');
  pictureInPicture.title = 'Picture in picture';
  pictureInPicture.append(actionLabel('PiP'));
  pictureInPicture.hidden = typeof window.RoomNative?.enterVideoPictureInPicture !== 'function';

  const heading = document.createElement('h2');
  heading.className = 'video-stage__title';
  heading.id = 'video-stage-title';
  heading.textContent = 'Focused camera';
  stage.setAttribute('aria-labelledby', heading.id);
  heading.setAttribute('aria-live', 'polite');

  header.append(back, pictureInPicture, heading);
  const notice = document.createElement('p');
  notice.className = 'video-stage__notice';
  notice.setAttribute('role', 'status');
  notice.setAttribute('aria-live', 'polite');
  notice.hidden = true;
  const focusArea = document.createElement('div');
  focusArea.className = 'video-stage__focus';
  focusArea.setAttribute('aria-label', 'Focused camera');
  focusArea.tabIndex = -1;

  const filmstrip = document.createElement('div');
  filmstrip.className = 'video-stage__filmstrip';
  filmstrip.setAttribute('role', 'group');
  filmstrip.setAttribute('aria-label', 'Other cameras. Select a thumbnail to switch focus.');

  stage.append(header, notice, focusArea, filmstrip);
  document.body.append(stage);

  let open = false;
  let focusedCard = null;
  let returnFocusCard = null;
  let historyEntry = false;
  let nextOrder = 0;
  let order = new Map();
  let priorInert = new Map();
  let refreshFrame = 0;
  const previousExitStage = window.castcorderExitStage;

  function cardsInStageAndGrid() {
    const unique = new Set([...cardSelector(grid), ...cardSelector(stage)]);
    return [...unique].filter((card) => card.isConnected);
  }

  function setGridCardSemantics(card) {
    if (card.id === 'local-camera-card') return;
    card.setAttribute('role', 'button');
    card.tabIndex = 0;
    card.setAttribute('aria-label', `Open ${cameraLabel(card)} full screen`);
  }

  function clearCardButtonSemantics(card) {
    card.removeAttribute('role');
    card.removeAttribute('tabindex');
    card.removeAttribute('aria-label');
  }

  function setBackgroundInert(inert) {
    if (inert) {
      priorInert = new Map();
      for (const child of document.body.children) {
        if (child === stage || child.id === 'camera-settings-dialog') continue;
        priorInert.set(child, child.inert);
        child.inert = true;
      }
      document.body.classList.add('video-stage-open');
      return;
    }
    for (const [child, wasInert] of priorInert) {
      if (child.isConnected) child.inert = wasInert;
    }
    priorInert.clear();
    document.body.classList.remove('video-stage-open');
  }

  function orderedCards() {
    const cards = cardsInStageAndGrid();
    for (const card of cards) {
      if (!order.has(card)) order.set(card, nextOrder++);
    }
    return cards.sort((a, b) => order.get(a) - order.get(b));
  }

  function makeThumbnail(card) {
    const slot = document.createElement('div');
    slot.className = 'video-stage__thumb';
    slot.dataset.stageSwitch = 'true';
    slot._stageCard = card;
    slot.tabIndex = 0;
    slot.setAttribute('role', 'button');
    slot.setAttribute('aria-pressed', 'false');
    slot.setAttribute('aria-label', `Switch focus to ${cameraLabel(card)}`);
    clearCardButtonSemantics(card);
    slot.append(card);
    return slot;
  }

  function refreshStage() {
    refreshFrame = 0;
    if (!open) return;
    const cards = orderedCards();
    if (!focusedCard?.isConnected || !cards.includes(focusedCard)) {
      closeStage();
      return;
    }

    const label = cameraLabel(focusedCard);
    if (heading.textContent !== label) heading.textContent = label;
    clearCardButtonSemantics(focusedCard);
    if (focusArea.firstElementChild !== focusedCard) {
      focusArea.textContent = '';
      focusArea.append(focusedCard);
    }

    const thumbnails = cards.filter((card) => card !== focusedCard);
    if (!thumbnails.length) {
      if (filmstrip.childElementCount !== 1 || !filmstrip.firstElementChild.classList.contains('video-stage__empty')) {
        const empty = document.createElement('p');
        empty.className = 'video-stage__empty';
        empty.textContent = 'Other cameras will appear here as your crew joins.';
        filmstrip.textContent = '';
        filmstrip.append(empty);
      }
      return;
    }

    const slots = [...filmstrip.children];
    const sameOrder = slots.length === thumbnails.length
      && slots.every((slot, index) => slot._stageCard === thumbnails[index]);
    if (sameOrder) {
      for (const slot of slots) {
        slot.setAttribute('aria-label', `Switch focus to ${cameraLabel(slot._stageCard)}`);
      }
      return;
    }
    filmstrip.textContent = '';
    filmstrip.append(...thumbnails.map(makeThumbnail));
  }

  function scheduleRefresh() {
    if (!open || refreshFrame) return;
    refreshFrame = requestAnimationFrame(refreshStage);
  }

  function openStage(card) {
    if (open || !grid.contains(card)) return;
    const cards = cardSelector(grid);
    order = new Map(cards.map((item, index) => [item, index]));
    nextOrder = cards.length;
    focusedCard = card;
    returnFocusCard = card;
    open = true;
    stage.hidden = false;
    notice.textContent = '';
    notice.hidden = true;
    pictureInPicture.hidden = typeof window.RoomNative?.enterVideoPictureInPicture !== 'function';
    setBackgroundInert(true);

    try {
      const priorState = history.state && typeof history.state === 'object' ? history.state : {};
      history.pushState({ ...priorState, [HISTORY_MARKER]: true }, '', location.href);
      historyEntry = true;
    } catch {
      historyEntry = false;
    }

    refreshStage();
    back.focus({ preventScroll: true });
  }

  function closeStage({ fromHistory = false } = {}) {
    if (!open) return;
    const shouldReturnHistory = historyEntry && !fromHistory;
    historyEntry = false;
    const cards = orderedCards();
    for (const card of cards) grid.append(card);
    focusArea.textContent = '';
    filmstrip.textContent = '';
    stage.hidden = true;
    setBackgroundInert(false);
    open = false;
    focusedCard = null;
    order.clear();
    if (shouldReturnHistory) history.back();
    const restore = returnFocusCard;
    returnFocusCard = null;
    if (restore?.isConnected) {
      setGridCardSemantics(restore);
      const control = restore.querySelector('#focus-local-camera') || restore;
      requestAnimationFrame(() => control.focus({ preventScroll: true }));
    }
  }

  function selectCard(card) {
    if (!open || !card?.isConnected || card === focusedCard) return;
    returnFocusCard = card;
    focusedCard = card;
    refreshStage();
    focusArea.focus({ preventScroll: true });
  }

  function exitStage() {
    if (!open) return false;
    closeStage();
    return true;
  }

  function enterPictureInPicture() {
    if (typeof window.RoomNative?.enterVideoPictureInPicture !== 'function') return;
    try {
      const result = window.RoomNative.enterVideoPictureInPicture();
      if (result === false) {
        notice.textContent = 'Android could not start picture in picture.';
        notice.hidden = false;
      }
    } catch (error) {
      notice.textContent = `Could not enter picture in picture: ${error?.message || 'Android rejected the request.'}`;
      notice.hidden = false;
    }
  }

  const onGridClick = (event) => {
    const button = event.target.closest?.('button');
    if (button && button.id !== 'focus-local-camera') return;
    const card = event.target.closest?.('.video-card');
    if (card && grid.contains(card)) openStage(card);
  };

  const onGridKeydown = (event) => {
    if (event.key !== 'Enter' && event.key !== ' ') return;
    if (event.target.closest?.('button, input, textarea, select, a, [contenteditable="true"]')) return;
    const card = event.target.closest?.('.video-card');
    if (!card || !grid.contains(card)) return;
    event.preventDefault();
    openStage(card);
  };

  const onStageClick = (event) => {
    if (event.target === stage) {
      closeStage();
      return;
    }
    if (event.target.closest?.('.video-stage__back')) {
      closeStage();
      return;
    }
    if (event.target.closest?.('.video-stage__pip')) {
      enterPictureInPicture();
      return;
    }
    const slot = event.target.closest?.('[data-stage-switch]');
    if (slot && stage.contains(slot)) selectCard(slot._stageCard);
  };

  const onStageKeydown = (event) => {
    const slot = event.target.closest?.('[data-stage-switch]');
    if (slot && (event.key === 'Enter' || event.key === ' ')) {
      event.preventDefault();
      selectCard(slot._stageCard);
      return;
    }
    if (event.key !== 'Tab') return;
    const controls = [...stage.querySelectorAll('button:not(:disabled), [role="button"][tabindex="0"]')]
      .filter((control) => control.getClientRects().length);
    if (!controls.length) return;
    const first = controls[0];
    const last = controls[controls.length - 1];
    if (event.shiftKey && (document.activeElement === first || !stage.contains(document.activeElement))) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && (document.activeElement === last || !stage.contains(document.activeElement))) {
      event.preventDefault();
      first.focus();
    }
  };

  const onDocumentKeydown = (event) => {
    if (open && event.key === 'Escape' && !root.querySelector('#camera-settings-dialog[open]')) {
      event.preventDefault();
      closeStage();
    }
  };

  const onPopState = () => {
    if (open) closeStage({ fromHistory: true });
  };

  grid.addEventListener('click', onGridClick);
  grid.addEventListener('keydown', onGridKeydown);
  stage.addEventListener('click', onStageClick);
  stage.addEventListener('keydown', onStageKeydown);
  document.addEventListener('keydown', onDocumentKeydown);
  window.addEventListener('popstate', onPopState);
  window.castcorderExitStage = exitStage;

  const observer = new MutationObserver(() => {
    for (const card of cardSelector(grid)) setGridCardSemantics(card);
    scheduleRefresh();
  });
  observer.observe(grid, { childList: true, subtree: true, characterData: true });
  observer.observe(stage, { childList: true, subtree: true, characterData: true });
  for (const card of cardSelector(grid)) setGridCardSemantics(card);

  return () => {
    closeStage();
    observer.disconnect();
    grid.removeEventListener('click', onGridClick);
    grid.removeEventListener('keydown', onGridKeydown);
    stage.removeEventListener('click', onStageClick);
    stage.removeEventListener('keydown', onStageKeydown);
    document.removeEventListener('keydown', onDocumentKeydown);
    window.removeEventListener('popstate', onPopState);
    if (window.castcorderExitStage === exitStage) {
      if (previousExitStage === undefined) delete window.castcorderExitStage;
      else window.castcorderExitStage = previousExitStage;
    }
    grid.dataset.videoStageReady = 'false';
    stage.remove();
  };
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', () => installVideoStage(), { once: true });
} else {
  installVideoStage();
}
