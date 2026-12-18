/* Castcorder local DOM picker. This file is only served by the loopback/dev
 * preview; it is not part of the Android APK or the release web assets. */
(() => {
  'use strict';

  const REVISION_POLL_MS = 1500;
  const INSTRUCTION_POLL_MS = 900;
  const MAX_INSTRUCTION_LENGTH = 2000;
  const MAX_TARGET_TEXT_LENGTH = 240;
  const STORAGE_PREFIX = 'castcorder-picker-v1:';
  const TERMINAL_STATUSES = new Set(['received', 'done', 'applied', 'complete', 'failed', 'error', 'rejected']);

  function escapeCssString(value) {
    return String(value)
      .replace(/\\/g, '\\\\')
      .replace(/"/g, '\\"')
      .replace(/\n/g, '\\a ')
      .replace(/\r/g, '\\d ')
      .replace(/\f/g, '\\c ');
  }

  function idSelector(id) {
    return `[id="${escapeCssString(id)}"]`;
  }

  function matchesExactly(documentLike, selector, element) {
    try {
      const matches = documentLike.querySelectorAll(selector);
      return matches.length === 1 && matches[0] === element;
    } catch {
      return false;
    }
  }

  function elementSegment(element) {
    const tag = String(element.localName || element.tagName || '').toLowerCase();
    if (!/^[a-z][a-z0-9-]*$/.test(tag)) return '*';
    const parent = element.parentElement;
    if (!parent || !parent.children) return tag;
    const sameTag = Array.from(parent.children).filter((sibling) =>
      String(sibling.localName || sibling.tagName || '').toLowerCase() === tag,
    );
    if (sameTag.length < 2) return tag;
    return `${tag}:nth-of-type(${sameTag.indexOf(element) + 1})`;
  }

  function buildUniqueSelector(element, documentLike = document) {
    if (!element || element.nodeType !== 1 || !documentLike?.querySelectorAll) return '';
    if (documentLike.documentElement?.contains && !documentLike.documentElement.contains(element)) return '';

    if (element.id) {
      const selector = idSelector(element.id);
      if (matchesExactly(documentLike, selector, element)) return selector;
    }

    const parts = [];
    let current = element;
    while (current?.nodeType === 1) {
      if (current.id) {
        const selector = idSelector(current.id);
        if (matchesExactly(documentLike, selector, current)) {
          parts.unshift(selector);
          break;
        }
      }
      parts.unshift(elementSegment(current));
      if (current === documentLike.documentElement) break;
      current = current.parentElement;
    }
    const selector = parts.join(' > ');
    return selector && matchesExactly(documentLike, selector, element) ? selector : '';
  }

  function visibleText(element) {
    const label = element.getAttribute?.('aria-label') || element.getAttribute?.('alt') || element.getAttribute?.('title');
    const content = label || element.innerText || element.textContent || '';
    return String(content).replace(/\s+/g, ' ').trim().slice(0, MAX_TARGET_TEXT_LENGTH);
  }

  function describeTarget(element, documentLike = document) {
    const selector = buildUniqueSelector(element, documentLike);
    if (!selector) return null;
    const target = {
      source: element.getAttribute?.('data-picker-source') || '',
      id: element.id || '',
      selector,
      tag: String(element.localName || element.tagName || '').toLowerCase(),
      text: visibleText(element),
    };
    return resolveTarget(target, documentLike) === element ? target : null;
  }

  function resolveTarget(target, documentLike = document) {
    if (!target || typeof target !== 'object' || !documentLike?.querySelectorAll) return null;
    const selector = String(target.selector || '');
    if (!selector) return null;
    let matches;
    try {
      matches = documentLike.querySelectorAll(selector);
    } catch {
      return null;
    }
    if (matches.length !== 1) return null;
    const element = matches[0];
    if (target.id && element.id !== target.id) return null;
    if (target.tag && String(element.localName || element.tagName || '').toLowerCase() !== target.tag) return null;
    if (target.source && element.getAttribute?.('data-picker-source') !== target.source) return null;
    return element;
  }

  function sourceFromStack(stack) {
    if (!stack) return '';
    for (const line of String(stack).split('\n')) {
      if (/picker\.js(?:[?:)]|$)/i.test(line)) continue;
      const match = line.match(/((?:https?|file|blob):\/\/[^\s)]+?\.(?:mjs|js))(?:[?#][^\s):]*)?:(\d+):(\d+)/i);
      if (!match) continue;
      try {
        const pathname = decodeURIComponent(new URL(match[1], location.href).pathname).replace(/^\/+/, '');
        return `${pathname}:${match[2]}:${match[3]}`;
      } catch {
        return '';
      }
    }
    return '';
  }

  function installCreateElementSourceTrace() {
    if (typeof Document === 'undefined' || !Document.prototype?.createElement) return;
    const original = Document.prototype.createElement;
    if (original.__castcorderPickerWrapped) return;
    function pickerCreateElement(...args) {
      const element = Reflect.apply(original, this, args);
      if (this === document && element?.setAttribute && !element.hasAttribute('data-picker-source')) {
        const source = sourceFromStack(new Error().stack);
        if (source) element.setAttribute('data-picker-source', source);
      }
      return element;
    }
    Object.defineProperty(pickerCreateElement, '__castcorderPickerWrapped', { value: true });
    Document.prototype.createElement = pickerCreateElement;
  }

  function statusLabel(status, message = '') {
    const normalized = String(status || '').toLowerCase();
    let label;
    if (normalized === 'queued' || normalized === 'accepted') label = 'Queued locally';
    else if (normalized === 'received') label = 'Received by the local agent';
    else if (normalized === 'processing' || normalized === 'working') label = 'Received · agent is working';
    else if (normalized === 'done' || normalized === 'applied' || normalized === 'complete') label = 'Edit applied';
    else if (normalized === 'failed' || normalized === 'error' || normalized === 'rejected') label = 'Edit failed';
    else label = normalized ? `Status · ${normalized}` : 'Waiting for local receipt';
    return message ? `${label} · ${message}` : label;
  }

  function installPicker() {
    if (!document.body || document.querySelector('[data-castcorder-picker-root]')) return;
    const host = document.createElement('div');
    host.setAttribute('data-castcorder-picker-root', '');
    host.setAttribute('data-picker-ui', '');
    host.style.cssText = 'position:fixed;inset:0;z-index:2147483646;pointer-events:none;contain:layout style;';
    const shadow = host.attachShadow({ mode: 'open' });
    shadow.innerHTML = `
      <style>
        :host{all:initial;color-scheme:dark;font:13px/1.45 system-ui,-apple-system,"Segoe UI",sans-serif}
        *{box-sizing:border-box}
        .highlight{position:fixed;display:none;pointer-events:none;border:2px solid #ffb347;background:rgba(255,179,71,.11);border-radius:4px;z-index:0}
        .highlight.selected{border-color:#b8f36b;background:rgba(184,243,107,.1)}
        .panel{position:absolute;right:18px;bottom:18px;width:min(390px,calc(100vw - 28px));max-height:min(82vh,620px);overflow:auto;padding:14px;background:#000;color:#fff;border:1px solid #4a4a4a;border-radius:12px;box-shadow:0 14px 48px rgba(0,0,0,.72);pointer-events:auto}
        .reopen{position:absolute;right:18px;bottom:18px;pointer-events:auto}
        .head{display:flex;align-items:center;gap:8px;margin-bottom:10px}
        .fruit{font-size:18px;line-height:1}
        .title{font-size:14px;font-weight:750;letter-spacing:.02em;flex:1}
        button{font:inherit;color:#fff;background:#111;border:1px solid #626262;border-radius:7px;padding:7px 10px;cursor:pointer}
        button:hover{background:#1b1b1b;border-color:#b8f36b}
        button:focus-visible,textarea:focus-visible{outline:2px solid #b8f36b;outline-offset:2px}
        button.primary{color:#000;background:#b8f36b;border-color:#b8f36b;font-weight:700}
        button.primary:hover{background:#d1ff95}
        button:disabled{opacity:.5;cursor:not-allowed}
        .row{display:flex;gap:7px;align-items:center}
        .tools{margin-bottom:10px}
        .state{min-height:20px;margin:8px 0;color:#e5e5e5}
        .sync{font-size:11px;color:#a6a6a6;min-height:16px;margin:-4px 0 8px}
        .target{padding:9px;margin:8px 0 10px;background:#090909;border:1px solid #363636;border-radius:8px}
        .target-empty{color:#aaa}
        .target-title{font-weight:700;color:#fff;overflow-wrap:anywhere}
        .detail{margin-top:4px;color:#bcbcbc;font-size:11px;overflow-wrap:anywhere}
        .preview{margin-top:5px;color:#d9d9d9;font-size:12px;white-space:pre-wrap;overflow-wrap:anywhere;max-height:54px;overflow:auto}
        textarea{display:block;width:100%;min-height:84px;resize:vertical;background:#080808;color:#fff;border:1px solid #555;border-radius:8px;padding:9px;font:13px/1.45 system-ui,-apple-system,"Segoe UI",sans-serif}
        textarea::placeholder{color:#999}
        .foot{display:flex;justify-content:space-between;gap:8px;align-items:center;margin-top:8px;color:#aaa;font-size:11px}
        .tip{color:#a6a6a6;font-size:11px;margin-top:8px}
        .sr{position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0}
        @media(max-width:520px){.panel{right:8px;bottom:8px;width:calc(100vw - 16px);max-height:76vh}}
      </style>
      <div class="highlight" aria-hidden="true"></div>
      <button type="button" class="reopen primary" hidden>🍊 Source picker</button>
      <section class="panel" role="region" aria-label="Castcorder source picker">
        <div class="head"><span class="fruit" aria-hidden="true">🍊</span><span class="title">Source picker</span><button type="button" class="close" aria-label="Hide source picker">Hide</button></div>
        <div class="row tools"><button type="button" class="pick primary">Pick element</button><button type="button" class="clear">Clear</button></div>
        <div class="target"><div class="target-title target-empty">No element selected</div><div class="detail"></div><div class="preview"></div></div>
        <form>
          <label class="sr" for="picker-instruction">Describe the edit for this element</label>
          <textarea id="picker-instruction" maxlength="2000" placeholder="Describe the change you want for this element…" required></textarea>
          <div class="foot"><span class="count">0 / 2000</span><button type="submit" class="send primary" disabled>Send edit</button></div>
        </form>
        <div class="state" role="status" aria-live="polite">Pick an element to inspect.</div>
        <div class="sync" aria-live="polite"></div>
        <div class="tip">Clicking selects only. The edit is sent after you type and press Send edit. Esc cancels picking.</div>
      </section>`;
    document.body.appendChild(host);
    // The desktop editor stays available while the app makes its background inert.
    new MutationObserver(() => { if (host.inert) host.inert = false; })
      .observe(host, { attributes: true, attributeFilter: ['inert'] });

    const panel = shadow.querySelector('.panel');
    const highlight = shadow.querySelector('.highlight');
    const pickButton = shadow.querySelector('.pick');
    const clearButton = shadow.querySelector('.clear');
    const closeButton = shadow.querySelector('.close');
    const reopenButton = shadow.querySelector('.reopen');
    const form = shadow.querySelector('form');
    const instructionInput = shadow.querySelector('textarea');
    const count = shadow.querySelector('.count');
    const sendButton = shadow.querySelector('.send');
    const targetTitle = shadow.querySelector('.target-title');
    const targetDetail = shadow.querySelector('.detail');
    const targetPreview = shadow.querySelector('.preview');
    const stateLabel = shadow.querySelector('.state');
    const syncLabel = shadow.querySelector('.sync');
    let picking = false;
    let selected = null;
    let hovered = null;
    let suppressPickClick = false;
    let busy = false;
    let lastFiles = null;
    let revisionTimer = 0;
    let jobTimer = 0;
    let pendingJob = null;
    let reloadQueued = false;

    function setState(message, kind = 'normal') {
      stateLabel.textContent = message;
      stateLabel.dataset.kind = kind;
    }

    function setSync(message) {
      syncLabel.textContent = message;
    }

    function selectedCssClass() {
      highlight.classList.toggle('selected', Boolean(selected));
    }

    function positionHighlight(element) {
      if (!element?.getBoundingClientRect || !element.isConnected) {
        highlight.style.display = 'none';
        return;
      }
      const rect = element.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) {
        highlight.style.display = 'none';
        return;
      }
      Object.assign(highlight.style, {
        display: 'block',
        left: `${Math.max(0, rect.left)}px`,
        top: `${Math.max(0, rect.top)}px`,
        width: `${Math.max(0, rect.width)}px`,
        height: `${Math.max(0, rect.height)}px`,
      });
      selectedCssClass();
    }

    function refreshHighlight() {
      positionHighlight(picking ? hovered : selected);
    }

    function renderTarget(target) {
      if (!target) {
        targetTitle.textContent = 'No element selected';
        targetTitle.classList.add('target-empty');
        targetDetail.textContent = '';
        targetPreview.textContent = '';
        sendButton.disabled = true;
        return;
      }
      targetTitle.classList.remove('target-empty');
      targetTitle.textContent = `${target.tag || 'element'}${target.id ? ` · #${target.id}` : ''}`;
      targetDetail.textContent = [target.source || 'Source location unavailable', target.selector].join(' · ');
      targetPreview.textContent = target.text ? `Text: ${target.text}` : 'No visible text captured.';
      sendButton.disabled = busy || !instructionInput.value.trim();
    }

    function setPicking(value) {
      picking = Boolean(value);
      pickButton.textContent = picking ? 'Cancel picking' : 'Pick element';
      pickButton.classList.toggle('primary', picking || !selected);
      panel.dataset.picking = picking ? 'true' : 'false';
      if (!picking) hovered = null;
      refreshHighlight();
      if (picking) setState('Move over an element, then click to select it.');
      else if (!selected) setState('Pick an element to inspect.');
    }

    function onPointerMove(event) {
      if (!picking) return;
      const element = document.elementFromPoint(event.clientX, event.clientY);
      if (!element || element === host || host.contains?.(element)) return;
      if (element.closest?.('[data-picker-ui]')) return;
      hovered = element;
      refreshHighlight();
    }

    function onPointerDown(event) {
      suppressPickClick = false;
      if (!picking || event.button !== 0) return;
      const path = typeof event.composedPath === 'function' ? event.composedPath() : [];
      if (path.includes(host) || event.target?.closest?.('[data-picker-ui]')) return;
      const element = path.find((node) => node?.nodeType === 1 && !node.closest?.('[data-picker-ui]'))
        || (event.target?.nodeType === 1 ? event.target : event.target?.parentElement);
      if (!element || element === document.documentElement || element === document.head) return;
      const target = describeTarget(element, document);
      suppressPickClick = true;
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation?.();
      if (!target || resolveTarget(target, document) !== element) {
        setState('Could not identify that element uniquely. Pick a nearby child or parent.','error');
        return;
      }
      selected = target;
      hovered = element;
      setPicking(false);
      renderTarget(selected);
      positionHighlight(element);
      setState('Selected. Type an instruction, then send it to the local agent.');
      instructionInput.focus();
    }

    function onClick(event) {
      if (!suppressPickClick || event.detail === 0) return;
      suppressPickClick = false;
      event.preventDefault();
      event.stopImmediatePropagation();
    }

    pickButton.addEventListener('click', () => setPicking(!picking));
    clearButton.addEventListener('click', () => {
      selected = null;
      hovered = null;
      renderTarget(null);
      refreshHighlight();
      setState('Selection cleared.');
    });
    closeButton.addEventListener('click', () => {
      setPicking(false);
      panel.hidden = true;
      reopenButton.hidden = false;
    });
    reopenButton.addEventListener('click', () => {
      panel.hidden = false;
      reopenButton.hidden = true;
    });
    instructionInput.addEventListener('input', () => {
      count.textContent = `${instructionInput.value.length} / ${MAX_INSTRUCTION_LENGTH}`;
      sendButton.disabled = busy || !selected || !instructionInput.value.trim();
    });
    form.addEventListener('submit', (event) => {
      event.preventDefault();
      void submitInstruction();
    });
    document.addEventListener('pointermove', onPointerMove, true);
    document.addEventListener('pointerdown', onPointerDown, true);
    document.addEventListener('pointercancel', () => { suppressPickClick = false; }, true);
    document.addEventListener('click', onClick, true);
    document.addEventListener('keydown', (event) => {
      if (event.key === 'Escape' && picking) {
        setPicking(false);
        setState('Picking cancelled.');
      }
    }, true);
    window.addEventListener('scroll', refreshHighlight, true);
    window.addEventListener('resize', refreshHighlight, { passive: true });

    function storageKey() {
      return `${STORAGE_PREFIX}${location.pathname}`;
    }

    function readPendingJob() {
      try {
        const value = sessionStorage.getItem(storageKey());
        return value ? JSON.parse(value) : null;
      } catch {
        return null;
      }
    }

    function savePendingJob(job) {
      try {
        if (job) sessionStorage.setItem(storageKey(), JSON.stringify(job));
        else sessionStorage.removeItem(storageKey());
      } catch {
        // The picker remains usable when storage is disabled; only reload recovery is lost.
      }
    }

    function setBusy(value) {
      busy = Boolean(value);
      instructionInput.disabled = busy;
      sendButton.disabled = busy || !selected || !instructionInput.value.trim();
    }

    async function fetchJson(path, options = {}) {
      const url = new URL(path, location.origin);
      if (url.origin !== location.origin) throw new Error('Picker requests must stay on this origin.');
      const response = await fetch(url.href, {
        mode: 'same-origin',
        credentials: 'same-origin',
        cache: 'no-store',
        headers: { Accept: 'application/json', ...(options.headers || {}) },
        ...options,
      });
      let body = {};
      try { body = await response.json(); } catch { /* Keep HTTP error handling useful for empty bodies. */ }
      if (!response.ok) throw new Error(body.message || body.error || `Local picker server returned ${response.status}.`);
      return body;
    }

    async function submitInstruction() {
      if (!selected || busy) return;
      const instruction = instructionInput.value.trim();
      if (!instruction || instruction.length > MAX_INSTRUCTION_LENGTH) return;
      const exactElement = resolveTarget(selected, document);
      if (!exactElement || !exactElement.isConnected) {
        setState('The selected element changed. Pick it again before sending.','error');
        return;
      }
      setBusy(true);
      setState('Sending the instruction to the local queue…');
      try {
        const result = await fetchJson('/__picker/instructions', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ target: selected, instruction }),
        });
        if (!result.id) throw new Error('The local queue did not return an instruction ID.');
        pendingJob = { id: String(result.id), status: String(result.status || 'queued') };
        savePendingJob(pendingJob);
        instructionInput.value = '';
        count.textContent = `0 / ${MAX_INSTRUCTION_LENGTH}`;
        setState(statusLabel(pendingJob.status));
        if (TERMINAL_STATUSES.has(pendingJob.status.toLowerCase())) {
          setBusy(false);
          savePendingJob(null);
          pendingJob = null;
        } else {
          scheduleJobPoll(0);
        }
      } catch (error) {
        setBusy(false);
        setState(error.message || 'Could not send the instruction.','error');
      }
    }

    function scheduleJobPoll(delay = INSTRUCTION_POLL_MS) {
      if (jobTimer) clearTimeout(jobTimer);
      if (!pendingJob) return;
      jobTimer = setTimeout(pollInstructionStatus, delay);
    }

    async function pollInstructionStatus() {
      if (!pendingJob) return;
      try {
        const response = await fetchJson(`/__picker/instructions/${encodeURIComponent(pendingJob.id)}`);
        const status = String(response.status || pendingJob.status || 'queued');
        pendingJob = { id: pendingJob.id, status };
        savePendingJob(pendingJob);
        setState(statusLabel(status, response.message || ''));
        if (TERMINAL_STATUSES.has(status.toLowerCase())) {
          pendingJob = null;
          savePendingJob(null);
          setBusy(false);
          return;
        }
      } catch (error) {
        setSync(error.message || 'Could not read local instruction status.');
      }
      scheduleJobPoll();
    }

    function pathExtension(path) {
      return String(path).split(/[?#]/, 1)[0].split('.').pop().toLowerCase();
    }

    function changedFiles(previous, current) {
      const keys = new Set([...Object.keys(previous || {}), ...Object.keys(current || {})]);
      return [...keys].filter((key) => previous?.[key] !== current?.[key]);
    }

    function bumpUrl(rawUrl, revision) {
      try {
        const url = new URL(rawUrl, location.href);
        url.searchParams.set('__picker_revision', String(revision).slice(0, 120));
        return url.href;
      } catch {
        return rawUrl;
      }
    }

    function refreshLinkedStylesheets(revision) {
      const links = [...document.querySelectorAll('link[rel~="stylesheet"][href]')];
      for (const link of links) link.href = bumpUrl(link.href, revision);
      return links.length;
    }

    function refreshImages(revision) {
      for (const image of document.querySelectorAll('img[src]')) image.src = bumpUrl(image.src, revision);
    }

    function queuePreviewReload() {
      if (reloadQueued) return;
      reloadQueued = true;
      try { sessionStorage.setItem(`${storageKey()}:notice`, 'Preview updated from live files.'); } catch { /* Optional. */ }
      setSync('Preview changed · reloading…');
      setTimeout(() => location.reload(), 80);
    }

    function showReloadNotice() {
      try {
        const key = `${storageKey()}:notice`;
        const notice = sessionStorage.getItem(key);
        if (notice) {
          sessionStorage.removeItem(key);
          setSync(notice);
        }
      } catch { /* Optional. */ }
    }

    async function pollRevision() {
      try {
        const response = await fetchJson('/__picker/revision');
        const files = response.files && typeof response.files === 'object' ? response.files : {};
        if (lastFiles === null) {
          lastFiles = files;
          setSync('Live file watcher connected.');
        } else {
          const changed = changedFiles(lastFiles, files);
          lastFiles = files;
          if (changed.length) {
            const cssOnly = changed.every((path) => pathExtension(path) === 'css');
            if (cssOnly) {
              const count = refreshLinkedStylesheets(response.revision);
              setSync(count ? `Styles refreshed · revision ${String(response.revision).slice(0, 12)}.` : 'CSS changed · no linked stylesheets to refresh.');
            } else if (changed.every((path) => ['png', 'webp', 'jpg', 'jpeg', 'svg', 'gif'].includes(pathExtension(path)))) {
              refreshImages(response.revision);
              setSync('Image assets refreshed.');
            } else {
              queuePreviewReload();
              return;
            }
          }
        }
      } catch {
        setSync('Waiting for the local live-edit server…');
      }
      revisionTimer = setTimeout(pollRevision, REVISION_POLL_MS);
    }

    document.addEventListener('visibilitychange', () => {
      if (!document.hidden) {
        refreshHighlight();
        if (!revisionTimer) void pollRevision();
        if (pendingJob && !jobTimer) scheduleJobPoll(0);
      }
    });
    window.addEventListener('pagehide', () => {
      if (revisionTimer) clearTimeout(revisionTimer);
      if (jobTimer) clearTimeout(jobTimer);
    }, { once: true });

    showReloadNotice();
    const restored = readPendingJob();
    if (restored?.id) {
      pendingJob = { id: String(restored.id), status: String(restored.status || 'queued') };
      setBusy(true);
      setState(statusLabel(pendingJob.status, 'checking receipt'));
      scheduleJobPoll(0);
    }
    void pollRevision();
    renderTarget(null);
    return { host, shadow, describeTarget, resolveTarget, buildUniqueSelector };
  }

  function start() {
    if (typeof document === 'undefined' || typeof window === 'undefined') return;
    installCreateElementSourceTrace();
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', () => installPicker(), { once: true });
    } else {
      installPicker();
    }
  }

  if (typeof window !== 'undefined') {
    Object.defineProperty(window, 'CastcorderPickerInternals', {
      configurable: true,
      value: Object.freeze({ buildUniqueSelector, describeTarget, resolveTarget, sourceFromStack }),
    });
    start();
  }
})();
