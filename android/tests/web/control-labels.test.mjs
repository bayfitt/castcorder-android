import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { initializeActionLabels } from '../../app/src/main/assets/control-labels.mjs';

function makePage(storage, bridge) {
  const body = { dataset: {} };
  const checkbox = new EventTarget();
  const page = {
    body,
    getElementById(id) {
      assert.equal(id, 'show-control-labels');
      return checkbox;
    },
  };
  return { page, checkbox, browser: { localStorage: storage, RoomNative: bridge } };
}

test('button labels default on, restore after reload, and update native playback', () => {
  const values = new Map();
  const calls = [];
  const storage = { getItem: key => values.get(key), setItem: (key, value) => values.set(key, value) };
  const bridge = { setControlLabelsVisible: visible => calls.push(visible) };
  const first = makePage(storage, bridge);
  initializeActionLabels(first.page, first.browser);
  assert.equal(first.checkbox.checked, true);
  assert.equal(first.page.body.dataset.controlLabels, 'on');

  first.checkbox.checked = false;
  first.checkbox.dispatchEvent(new Event('change'));
  assert.equal(first.page.body.dataset.controlLabels, 'off');

  const reopened = makePage(storage, bridge);
  initializeActionLabels(reopened.page, reopened.browser);
  assert.equal(reopened.checkbox.checked, false);
  reopened.checkbox.checked = true;
  reopened.checkbox.dispatchEvent(new Event('change'));
  assert.deepEqual(calls, [true, false, false, true]);
  assert.equal(reopened.page.body.dataset.controlLabels, 'on');
  assert.equal(values.get('castcorder.controlLabels'), 'on');
});

test('button labels can change while storage and the native bridge are unavailable', () => {
  const unavailable = () => { throw new Error('unavailable'); };
  const { page, checkbox, browser } = makePage(
    { getItem: unavailable, setItem: unavailable }, { setControlLabelsVisible: unavailable },
  );
  initializeActionLabels(page, browser);
  assert.equal(checkbox.checked, true);
  checkbox.checked = false;
  checkbox.dispatchEvent(new Event('change'));
  assert.equal(page.body.dataset.controlLabels, 'off');
});

test('static actions include a label and a two-state icon', () => {
  const assets = new URL('../../app/src/main/assets/', import.meta.url);
  const html = readFileSync(new URL('index.html', assets), 'utf8');
  const css = readFileSync(new URL('button-surfaces.css', assets), 'utf8');
  const buttons = [...html.matchAll(/<button\b([^>]*)>(.*?)<\/button>/gs)];
  assert.ok(buttons.length > 0);
  for (const [, tag, contents] of buttons) {
    const icon = tag.match(/\bdata-icon="([a-z]+)"/)?.[1];
    assert.ok(icon, `missing icon: ${tag}`);
    assert.match(contents, /class="control-label">[^<]+/);
    assert.ok(css.includes(`[data-icon="${icon}"]`));
  }
  for (const [, file] of css.matchAll(/url\("\.\/(real-controls\/[a-z-]+\.webp)"\)/g)) {
    assert.equal(readFileSync(new URL(file, assets), { encoding: 'utf8' }).slice(8, 12), 'WEBP');
  }
  assert.match(html, /id="show-control-labels" type="checkbox" checked/);
});
