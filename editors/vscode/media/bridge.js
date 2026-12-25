'use strict';
// Runs before the web app's own script (ene-web/assets/app.js) and gives it
// what a browser page has: requests, the event stream, pictures and links all
// go through the extension. Below that, the editor's bar under the message box.
/* global S, send, newChat, toggleSidebar, openSettings, autosize */
(() => {
  const vscode = acquireVsCodeApi();
  const post = (message) => vscode.postMessage(message);
  const waiting = new Map();
  let nextId = 1;
  let source;
  let withContext = true;
  let context = '';

  function relay(path, options = {}) {
    const id = nextId++;
    return new Promise((resolve) => {
      waiting.set(id, resolve);
      post({
        t: 'fetch', id, path, method: options.method ?? 'GET', headers: options.headers ?? {}, body: options.body,
        withContext: withContext && context !== '',
      });
    });
  }

  window.fetch = async (path, options = {}) => {
    const body = options.body instanceof Blob ? await options.body.arrayBuffer() : options.body;
    const { status, statusText, bytes } = await relay(path, { ...options, body });
    return new Response(bytes, { status, statusText });
  };

  window.EventSource = class {
    constructor() {
      source = this;
      post({ t: 'events' });
    }
  };

  // The page keeps the chat's id in its address; here the extension keeps it.
  window.history.replaceState = (_state, _title, url) => {
    const chat = /chat=(\d+)/.exec(url ?? '');
    if (chat) post({ t: 'current', id: Number(chat[1]) });
  };

  // ----- pictures and links

  const pictures = new Map(); // server path -> promise of a blob: URL
  const originals = new Map(); // blob: URL -> server path

  function load(image) {
    const path = image.getAttribute('src');
    if (!path?.startsWith('/')) return;
    if (!pictures.has(path)) {
      pictures.set(path, relay(path).then(({ status, type, bytes }) => {
        if (status !== 200) return '';
        const url = URL.createObjectURL(new Blob([bytes], { type }));
        originals.set(url, path);
        return url;
      }));
    }
    pictures.get(path).then((url) => {
      if (url && image.getAttribute('src') === path) image.src = url;
    });
  }

  new MutationObserver((changes) => {
    for (const { type, target, addedNodes } of changes) {
      if (type === 'attributes') load(target);
      for (const node of addedNodes) {
        if (!(node instanceof Element)) continue;
        if (node.matches('img')) load(node);
        node.querySelectorAll('img').forEach(load);
      }
    }
  }).observe(document, { subtree: true, childList: true, attributes: true, attributeFilter: ['src'] });

  // Before the page's own handler: links open in the editor or the browser.
  window.addEventListener('click', (event) => {
    const link = event.target instanceof Element && event.target.closest('a[href]');
    const href = link && link.getAttribute('href');
    if (!href || href.startsWith('#')) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    post({ t: 'open', href: originals.get(href) ?? href });
  }, true);

  // ----- the editor's bar

  function button(label, title, onClick, className = 'btn small') {
    const node = document.createElement('button');
    node.type = 'button';
    node.className = className;
    node.textContent = label;
    node.title = title;
    node.addEventListener('click', onClick);
    return node;
  }

  const bar = document.createElement('section');
  bar.id = 'editor-bar';
  const changes = document.createElement('div');
  const chip = button('', 'Send this file or selection with the message', () => {
    withContext = !withContext;
    showContext();
  }, 'chip');
  const tools = document.createElement('div');
  tools.className = 'row';
  tools.append(chip, button('@', 'Mention a file', () => post({ t: 'attach' })));
  bar.append(changes, tools);
  document.getElementById('main').append(bar);

  function showContext() {
    chip.hidden = context === '';
    chip.textContent = context;
    chip.classList.toggle('off', !withContext);
    chip.setAttribute('aria-pressed', String(withContext));
  }

  function showChanges(files) {
    changes.replaceChildren();
    if (files.length === 0) return;
    const title = document.createElement('div');
    title.className = 'muted';
    title.textContent = `Changed files (${files.length})`;
    changes.append(title);
    for (const { file, label, created } of files) {
      const row = document.createElement('div');
      row.className = 'row';
      const act = (t) => () => post({ t, file });
      row.append(
        button(created ? `${label} (new)` : label, 'Show what ene changed', act('diff'), 'ghost grow ellipsis'),
        button('Keep', 'Accept the change', act('keep')),
        button('Revert', "Put back the file as it was before ene's first edit", act('revert')),
      );
      changes.append(row);
    }
  }

  // ----- what the extension asks for

  /** The message box, once the page shows a chat. */
  async function messageBox() {
    for (;;) {
      const area = document.getElementById('composer');
      if (area && S.current !== null) return area;
      if (S.state && S.screen !== 'chat') document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
  }

  async function insert(text) {
    const area = await messageBox();
    const { selectionStart: start, selectionEnd: end, value } = area;
    area.setRangeText((start > 0 && !/\s/.test(value[start - 1]) ? ' ' : '') + text, start, end, 'end');
    area.dispatchEvent(new Event('input'));
    area.focus();
  }

  /** Sends `text` as it is, keeping what is being typed. */
  async function sendNow(text) {
    const area = await messageBox();
    const chat = S.current;
    const draft = area.value;
    const wanted = withContext;
    area.value = text;
    withContext = false;
    const sent = send();
    withContext = wanted;
    await sent;
    S.drafts[chat] = draft;
    const now = document.getElementById('composer');
    if (now && S.current === chat) {
      now.value = draft;
      autosize(now);
    }
  }

  window.addEventListener('message', async ({ data }) => {
    switch (data.t) {
      case 'response':
        waiting.get(data.id)?.(data);
        waiting.delete(data.id);
        break;
      case 'event':
        source?.onmessage?.({ data: data.data });
        break;
      case 'disconnected':
        source?.onerror?.();
        break;
      case 'context':
        context = data.label;
        showContext();
        break;
      case 'changes':
        showChanges(data.files);
        break;
      case 'insert':
        await insert(data.text);
        break;
      case 'send':
        await sendNow(data.text);
        break;
      case 'focus':
        (await messageBox()).focus();
        break;
      case 'newChat':
        await newChat();
        break;
      case 'chats':
        toggleSidebar();
        break;
      case 'settings':
        openSettings();
        break;
    }
  });
  showContext();
  post({ t: 'ready' });
})();
