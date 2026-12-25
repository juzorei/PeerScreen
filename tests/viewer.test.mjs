import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

// Execute the shipped viewer, not a copy of its event handlers. All I/O stays in memory.
const source = readFileSync(new URL('../src/web.rs', import.meta.url), 'utf8');
const script = source.match(/<script>([\s\S]*?)<\/script>/)[1];
const response = (status, data = {}) => ({ status, ok: status === 200, json: async () => data });

function element() {
  const handlers = new Map();
  return {
    disabled: false,
    addEventListener(type, handler) { handlers.set(type, handler); },
    emit(type, event = {}) { return handlers.get(type)?.({ preventDefault() {}, ...event }); },
    appendChild() {},
    getBoundingClientRect() { return { left: 0, top: 0, width: 800, height: 600 }; },
  };
}

async function viewer({ confirm = () => true, post } = {}) {
  const nodes = new Map();
  function get(id) {
    if (!nodes.has(id)) nodes.set(id, element());
    return nodes.get(id);
  }
  const sent = [];
  const posts = [];
  const window = { ...element(), confirm };
  const connected = Promise.withResolvers();
  class Socket {
    readyState = 1;
    constructor() { connected.resolve(this); }
    send(payload) { sent.push(JSON.parse(payload)); }
    close() { this.readyState = 3; }
  }
  const timers = new Map();
  let nextId = 0;
  function runTimers() {
    for (const [id, fn] of timers) {
      timers.delete(id);
      fn();
    }
  }
  runInNewContext(script, {
    setTimeout(fn) { timers.set(++nextId, fn); return nextId; },
    clearTimeout(id) { timers.delete(id); },
    window, document: { getElementById: get, createElement: element },
    location: { search: '', host: 'fixture.invalid', protocol: 'https:' },
    URLSearchParams, WebSocket: Socket,
    URL: { createObjectURL: () => `blob:fixture-${++nextId}`, revokeObjectURL() {} },
    fetch: async (url, options) => {
      if (options.method === 'POST') {
        posts.push({ url, body: options.body });
        return post(posts.length);
      }
      if (url === '/api/monitors') return response(200, { monitors: [] });
      if (url === '/api/files') return response(200, { files: [] });
      throw new Error('Unexpected request: ' + url);
    },
  });
  const socket = await connected.promise;
  const screen = get('screen');
  function frame(geometry) {
    if (geometry !== undefined) socket.onmessage({ data: `geometry:${geometry}` });
    socket.onmessage({ data: {} });
    screen.currentSrc = screen.src;
    screen.emit('load');
  }
  return { get, window, socket, sent, posts, screen, frame, runTimers };
}

test('only supported keys reach the socket; modifiers travel with the actual key', async () => {
  const { window, sent } = await viewer();
  for (const key of ['Control', 'Shift', 'Alt', 'Meta', 'AltGraph', 'Dead', 'Unidentified', 'F13', 'ab', '', '\n']) {
    window.emit('keydown', { key });
  }
  window.emit('keydown', { key: 'x', target: { closest: () => true } });
  window.emit('keydown', { key: 'c', ctrlKey: true, shiftKey: true });
  window.emit('keydown', { key: 'ArrowRight', altKey: true, metaKey: true });
  for (const key of [' ', 'Enter', 'F12', 'Й', '\u{1d11e}']) window.emit('keydown', { key });
  assert.deepEqual(sent, [
    { type: 'key', key: 'c', modifiers: ['ctrl', 'shift'] },
    { type: 'key', key: 'ArrowRight', modifiers: ['alt', 'meta'] },
    ...['Space', 'Enter', 'F12', 'Й', '\u{1d11e}'].map(key => ({ type: 'key', key, modifiers: [] })),
  ]);
});

test('wheel units preserve sign, fractional remainders and reversals', async () => {
  const { screen, sent } = await viewer();
  const wheel = (deltaY, deltaMode = 0) => screen.emit('wheel', { deltaY, deltaMode });
  for (let i = 0; i < 9; i++) wheel(10);
  assert.deepEqual(sent, []);
  wheel(40);     // +1, 30 pixels left
  wheel(-130);   // -1, no remainder
  wheel(0.25, 1);
  wheel(1.75, 1);
  wheel(-1, 2);  // 600 px page
  wheel(0);
  wheel(Number.NaN);
  wheel(100, 999);
  assert.deepEqual(sent, [1, -1, 2, -6].map(dy => ({ type: 'scroll', dy })));
});

test('position events and wheel remainders do not cross stream boundaries', async () => {
  const { get, screen, sent, socket } = await viewer();
  const click = () => screen.emit('contextmenu', { clientX: 400, clientY: 300 });
  click();
  socket.onmessage({ data: 'geometry:1' });
  socket.onmessage({ data: {} });
  click(); // Not decoded yet.
  screen.currentSrc = screen.src;
  screen.emit('load');
  click();
  socket.onmessage({ data: 'capture error: fixture' });
  click();
  screen.emit('wheel', { deltaY: 60, deltaMode: 0 });
  get('monitor-select').value = '1';
  get('apply-stream').emit('click');
  click();
  screen.emit('wheel', { deltaY: 40, deltaMode: 0 });
  assert.deepEqual(sent, [{ type: 'click', x: 0.5, y: 0.5, button: 'right', geometry: 1 }]);
});

const start = { button: 0, clientX: 200, clientY: 150 };
const end = { button: 0, clientX: 600, clientY: 450 };

test('a legacy or unmapped JPEG remains visible but cannot queue input for a later mapping', async () => {
  const { screen, sent, frame, runTimers } = await viewer();
  frame();
  assert.ok(screen.currentSrc);
  screen.emit('contextmenu', start);
  frame('off');
  screen.emit('click', start);
  frame(2);
  runTimers();
  assert.deepEqual(sent, []);
});

test('a geometry change cancels a delayed click and waits for a new decode', async () => {
  const { screen, sent, socket, frame, runTimers } = await viewer();
  frame(1);
  const old = screen.src;
  screen.emit('click', start);
  socket.onmessage({ data: 'geometry:2' });
  socket.onmessage({ data: {} });
  screen.currentSrc = old;
  screen.emit('load');
  screen.emit('contextmenu', end);
  runTimers();
  assert.deepEqual(sent, []);
  frame();
  screen.emit('dblclick', end);
  assert.deepEqual(sent, [{ type: 'click', x: 0.75, y: 0.75, count: 2, button: 'left', geometry: 2 }]);
});

test('drag and its follow-up click cannot cross a mapping change or outage', async () => {
  for (const first of [1, 'off']) {
    const { screen, sent, frame, runTimers } = await viewer();
    frame(first);
    screen.emit('pointerdown', start);
    frame(2);
    screen.emit('pointerup', end);
    screen.emit('click', end);
    runTimers();
    assert.deepEqual(sent, []);
    screen.emit('pointerdown', start);
    frame();
    screen.emit('pointerup', end);
    assert.deepEqual(sent, [{ type: 'drag', x1: 0.25, y1: 0.25, x2: 0.75, y2: 0.75, geometry: 2 }]);
  }
});

test('ordinary frames preserve clicks, but losing and recovering geometry invalidates them', async () => {
  const { screen, frame, sent, runTimers } = await viewer();
  frame(1);
  screen.emit('click', start);
  frame();
  runTimers();
  assert.deepEqual(sent, [{ type: 'click', x: 0.25, y: 0.25, button: 'left', geometry: 1 }]);
  screen.emit('click', end);
  frame('off');
  frame(3);
  runTimers();
  assert.equal(sent.length, 1);
});

test('a failed decode cancels a gesture; the next JPEG can restore the same mapping', async () => {
  const { screen, sent, frame, runTimers } = await viewer();
  frame(1);
  screen.emit('click', start);
  screen.emit('error');
  screen.emit('load'); // Late load from the discarded URL.
  screen.emit('contextmenu', end);
  frame();
  runTimers();
  assert.deepEqual(sent, []);
  screen.emit('contextmenu', start);
  assert.deepEqual(sent, [{ type: 'click', x: 0.25, y: 0.25, button: 'right', geometry: 1 }]);
});

test('a right press and the second half of a double click cannot migrate to a new frame mapping', async () => {
  const { screen, sent, frame, runTimers } = await viewer();
  frame(1);
  screen.emit('pointerdown', { ...start, button: 2 });
  frame(2);
  screen.emit('pointerup', { ...start, button: 2 });
  screen.emit('contextmenu', start);
  screen.emit('pointerdown', start);
  screen.emit('pointerup', start);
  screen.emit('click', { ...start, detail: 1 });
  frame(3);
  screen.emit('pointerdown', start);
  screen.emit('pointerup', start);
  screen.emit('click', { ...start, detail: 2 });
  screen.emit('dblclick', { ...start, detail: 2 });
  runTimers();
  assert.deepEqual(sent, []);
});

test('a click dispatched after pointerup stays bound to the original press', async () => {
  const { screen, sent, frame, runTimers } = await viewer();
  frame(1);
  screen.emit('pointerdown', start);
  screen.emit('pointerup', start);
  frame(2);
  screen.emit('click', { ...start, detail: 1 });
  runTimers();
  assert.deepEqual(sent, []);
  for (const detail of [1, 2]) {
    screen.emit('pointerdown', end);
    frame();
    screen.emit('pointerup', end);
    screen.emit('click', { ...end, detail });
  }
  screen.emit('dblclick', { ...end, detail: 2 });
  runTimers();
  assert.deepEqual(sent, [{ type: 'click', x: 0.75, y: 0.75, button: 'left', count: 2, geometry: 2 }]);
});

test('a delayed 409 retries the original File, never the new selection', async () => {
  const first = Promise.withResolvers();
  const confirmations = [];
  const { get, posts } = await viewer({
    post: n => n === 1 ? first.promise : response(200),
    confirm: message => { confirmations.push(message); return true; },
  });
  const input = get('file-input');
  const button = get('file-upload');
  const original = new File(['one'], 'one file.txt');
  input.files = [original];
  const pending = button.emit('click');
  input.files = [new File(['two'], 'other.txt')];
  input.value = 'other.txt';
  const competing = button.emit('click');
  first.resolve(response(409));
  await Promise.all([pending, competing]);
  assert.equal(posts.length, 2);
  assert.equal(confirmations.length, 1);
  assert.match(confirmations[0], /one file\.txt/);
  assert.equal(posts[0].url, '/api/files?name=one+file.txt');
  assert.equal(posts[1].url, '/api/files?name=one+file.txt&overwrite=true');
  assert.equal(posts[0].body, original);
  assert.equal(posts[1].body, original);
  assert.equal(input.value, 'other.txt');
  assert.equal(button.disabled || input.disabled, false);
});

test('cancel or a failed retry unlocks uploads without clearing the selected file', async () => {
  for (const accept of [false, true]) {
    const { get, posts } = await viewer({ post: () => response(409), confirm: () => accept });
    const input = get('file-input');
    input.files = [new File(['fixture'], 'fixture.txt')];
    input.value = 'fixture.txt';
    const button = get('file-upload');
    const pending = button.emit('click');
    assert.equal(button.disabled && input.disabled, true);
    await pending;
    assert.equal(posts.length, accept ? 2 : 1);
    assert.equal(button.disabled || input.disabled, false);
    assert.equal(input.value, 'fixture.txt');
  }
});
