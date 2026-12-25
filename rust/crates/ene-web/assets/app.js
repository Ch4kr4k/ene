// ene --web: the page. The server keeps the state; this shows it, follows
// /api/events and sends what the user does to /api. No libraries: replies
// arrive as HTML rendered (and sanitized) by the server.
'use strict';

// ----- state ------------------------------------------------------------

const S = {
  state: null,          // /api/state
  current: null,        // the chat on screen
  chats: {},            // id -> {meta, items}
  loading: {},          // id -> events buffered while its snapshot loads
  screen: 'chat',       // chat | settings | project
  listTab: 'chats',     // chats | terminal
  search: '',
  selecting: false,
  selected: new Set(),
  collapsed: new Set(JSON.parse(localStorage.getItem('ene.collapsed') || '[]')),
  open: {},             // "chat:index" -> details open?
  editing: null,        // {chat, index}
  drafts: {},           // chat -> composer text
  renamingTitle: false,
  renamingSession: null, // session path
  settingsTab: 'general',
  settings: null,
  settingsNotice: null,
  project: null,        // the project form
  connected: false,
};

const $ = (selector, root = document) => root.querySelector(selector);

function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  if (props) {
    for (const [key, value] of Object.entries(props)) {
      if (value === null || value === undefined || value === false) continue;
      if (key === 'class') el.className = value;
      else if (key === 'html') el.innerHTML = value;
      else if (key === 'value') el.value = value;
      else if (key === 'checked') el.checked = !!value;
      else if (key === 'style' && typeof value === 'object') Object.assign(el.style, value);
      else if (key.startsWith('on') && typeof value === 'function') el.addEventListener(key.slice(2), value);
      else el.setAttribute(key, value === true ? '' : value);
    }
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

/** Replaces an element's children, skipping null and false. */
function put(el, ...kids) {
  el.replaceChildren(...kids.flat(Infinity).filter((kid) => kid !== null && kid !== undefined && kid !== false));
}

async function api(path, body) {
  const options = body === undefined ? {} : {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Ene': '1' },
    body: JSON.stringify(body),
  };
  const response = await fetch('/api' + path, options);
  let data;
  try { data = await response.json(); } catch { data = { ok: false, error: response.statusText || 'request failed' }; }
  if (!response.ok || data.ok === false) throw new Error(data.error || response.statusText);
  return data;
}

async function attempt(promise, success) {
  try {
    const result = await promise;
    if (success) toast(typeof success === 'function' ? success(result) : success, true);
    return result;
  } catch (error) {
    toast(error.message, false);
    return null;
  }
}

function toast(text, ok = true) {
  if (!text) return;
  const el = h('div', { class: 'toast' + (ok ? '' : ' bad') }, text);
  $('#toasts').append(el);
  setTimeout(() => el.remove(), ok ? 3500 : 7000);
}

async function copy(text) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const area = h('textarea', { style: { position: 'fixed', opacity: '0' } });
    area.value = text;
    document.body.append(area);
    area.select();
    document.execCommand('copy');
    area.remove();
  }
  toast('Copied', true);
}

const fileUrl = (path, download) => '/api/file?path=' + encodeURIComponent(path) + (download ? '&download=1' : '');
const isImage = (path) => /\.(png|jpe?g|gif|webp|bmp|svg|avif)$/i.test(path);
const prefs = () => (S.state ? S.state.prefs : {});
const chat = () => S.chats[S.current];

// ----- loading and events -----------------------------------------------

let stateTimer = null;
function scheduleState() {
  clearTimeout(stateTimer);
  stateTimer = setTimeout(loadState, 120);
}

async function loadState() {
  try {
    S.state = await api('/state');
  } catch (error) {
    toast(error.message, false);
    return;
  }
  applyPrefs();
  renderSidebar();
  if (S.screen === 'chat') renderHeader();
}

function applyPrefs() {
  const p = prefs();
  document.body.classList.toggle('light', !!p.light_theme);
  document.body.classList.toggle('dark', !p.light_theme);
  document.body.classList.toggle('sidebar-hidden', !!p.sidebar_hidden);
  document.documentElement.style.setProperty('--text-size', (p.text_size || 15) + 'px');
}

async function loadChat(id) {
  S.loading[id] = [];
  let snapshot;
  try {
    snapshot = await api('/chat/' + id);
  } catch (error) {
    delete S.loading[id];
    throw error;
  }
  S.chats[id] = { meta: snapshot.meta, items: snapshot.items };
  const buffered = S.loading[id] || [];
  delete S.loading[id];
  for (const event of buffered) applyChatEvent(event, false);
}

function connect() {
  const source = new EventSource('/api/events');
  source.onmessage = (message) => {
    let event;
    try { event = JSON.parse(message.data); } catch { return; }
    onEvent(event);
  };
  source.onerror = () => {
    S.connected = false;
    showConnection();
  };
}

function showConnection() {
  let el = $('#conn');
  if (S.connected) { if (el) el.remove(); return; }
  if (!el) document.body.append(h('div', { id: 'conn', class: 'conn' }, 'Reconnecting to ene…'));
}

async function resync() {
  await loadState();
  const ids = Object.keys(S.chats).map(Number);
  for (const id of ids) {
    if (!S.state.chats.some((meta) => meta.id === id)) delete S.chats[id];
  }
  if (S.current !== null && S.state.chats.some((meta) => meta.id === S.current)) {
    try { await loadChat(S.current); } catch { /* shown by the toast */ }
  }
  render();
}

function onEvent(event) {
  switch (event.t) {
    case 'hello':
      S.connected = true;
      showConnection();
      resync();
      break;
    case 'resync':
      resync();
      break;
    case 'state':
      scheduleState();
      break;
    case 'notice':
      toast(event.text, event.ok !== false);
      break;
    case 'notify':
      notifyUser(event);
      break;
    case 'closed':
      delete S.chats[event.id];
      if (S.current === event.id) newChat();
      scheduleState();
      break;
    case 'chat':
    case 'item':
    case 'truncate':
      if (S.loading[event.id]) S.loading[event.id].push(event);
      else applyChatEvent(event, true);
      break;
    default:
      break;
  }
}

function applyChatEvent(event, live) {
  const c = S.chats[event.id];
  if (event.t === 'chat' && S.state) {
    // The sidebar's view of open chats.
    const list = S.state.chats;
    const at = list.findIndex((meta) => meta.id === event.id);
    if (at >= 0) list[at] = event.meta; else list.push(event.meta);
  }
  if (!c) {
    if (live && event.t === 'chat') scheduleSidebar();
    return;
  }
  if (event.seq <= c.meta.seq) return;
  const current = event.id === S.current && S.screen === 'chat';
  if (event.t === 'chat') {
    const wasBusy = c.meta.busy;
    c.meta = event.meta;
    if (live) {
      if (current) {
        renderHeader();
        renderFooter();
        if (wasBusy !== c.meta.busy) refreshTail();
      }
      scheduleSidebar();
      updateTitle();
    }
    return;
  }
  c.meta.seq = event.seq;
  if (event.t === 'truncate') {
    c.items.length = event.len;
    c.meta.len = event.len;
    if (live && current) renderMessages();
    return;
  }
  // An item, new or changed.
  if (event.index > c.items.length) {
    // Missed something: fetch the chat again.
    if (live) loadChat(event.id).then(() => { if (event.id === S.current) renderMessages(); });
    return;
  }
  c.items[event.index] = event.item;
  c.meta.len = Math.max(c.meta.len || 0, event.len || c.items.length);
  if (live && current) updateItem(event.index);
}

let sidebarTimer = null;
function scheduleSidebar() {
  clearTimeout(sidebarTimer);
  sidebarTimer = setTimeout(renderSidebar, 150);
}

function notifyUser(event) {
  if (!('Notification' in window) || Notification.permission !== 'granted') return;
  if (!document.hidden && event.id === S.current) return;
  try {
    const note = new Notification(event.title, { body: event.body || '', icon: '/icon.png', tag: 'ene-' + event.id });
    note.onclick = () => { window.focus(); selectChat(event.id); note.close(); };
  } catch { /* some browsers only allow it from a service worker */ }
}

function askNotificationPermission() {
  if ('Notification' in window && Notification.permission === 'default') {
    Notification.requestPermission().catch(() => {});
  }
}

// ----- navigation -------------------------------------------------------

async function selectChat(id) {
  S.screen = 'chat';
  if (S.current !== null && S.current !== id) saveDraft();
  S.current = id;
  S.editing = null;
  S.renamingTitle = false;
  history.replaceState(null, '', '#chat=' + id);
  if (!S.chats[id]) {
    try { await loadChat(id); } catch (error) { toast(error.message, false); return; }
  }
  if (window.innerWidth <= 820 && !prefs().sidebar_hidden) setPref('sidebar_hidden', true);
  render();
  scrollToBottom(true);
  focusComposer();
}

async function newChat(options = {}) {
  const result = await attempt(api('/chat/new', options));
  if (result) {
    delete S.chats[result.id];
    S.drafts[result.id] = '';
    await selectChat(result.id);
  }
}

async function openSession(path) {
  if (S.selecting) {
    if (S.selected.has(path)) S.selected.delete(path); else S.selected.add(path);
    renderSidebar();
    return;
  }
  const result = await attempt(api('/chat/open', { path }));
  if (result) await selectChat(result.id);
}

function setPref(key, value) {
  if (S.state) S.state.prefs[key] = value;
  applyPrefs();
  return attempt(api('/prefs', { [key]: value }));
}

function toggleSidebar() {
  setPref('sidebar_hidden', !prefs().sidebar_hidden);
}

function openSettings(tab) {
  saveDraft();
  S.screen = 'settings';
  if (tab) S.settingsTab = tab;
  S.settingsNotice = null;
  loadSettings();
  render();
}

async function loadSettings() {
  const settings = await attempt(api('/settings'));
  if (settings) {
    S.settings = settings;
    if (S.screen === 'settings') renderView();
  }
}

function render() {
  applyPrefs();
  renderSidebar();
  renderHeader();
  renderView();
  renderFooter();
  updateTitle();
}

function updateTitle() {
  const c = chat();
  let title = 'Ene';
  if (S.screen === 'settings') title = 'Settings — Ene';
  else if (c && c.meta.incognito) title = 'Incognito — Ene';
  else if (c && (c.meta.session_path || c.items.length)) title = c.meta.title + ' — Ene';
  if (c && c.meta.busy) title = '● ' + title;
  document.title = title;
}

// ----- sidebar ----------------------------------------------------------

function matches(session) {
  const query = S.search.toLowerCase();
  return !query || session.title.toLowerCase().includes(query) || String(session.workspace).toLowerCase().includes(query);
}

function renderSidebar() {
  const side = $('#sidebar');
  if (!S.state) { put(side); return; }
  const st = S.state;
  const currentPath = chat() ? chat().meta.session_path : null;

  const top = h('div', { class: 'side-top' },
    h('div', { class: 'brand' }, h('img', { src: '/icon.png', alt: '' }), 'Ene',
      h('span', { class: 'grow' }),
      h('button', { class: 'icon-btn', title: 'Hide the sidebar (Ctrl+B)', onclick: toggleSidebar }, '⟨')),
    h('div', { class: 'new-row' },
      h('button', { class: 'btn primary', title: 'New chat (Alt+N)', onclick: () => newChat() }, '＋ New chat'),
      h('button', { class: 'btn', title: 'A chat that saves nothing (Alt+Shift+N)', onclick: () => newChat({ incognito: true }) }, '🕶 Incognito')),
    h('input', {
      type: 'search', id: 'search', placeholder: 'Search chats (Ctrl+K)', value: S.search,
      oninput: (e) => { S.search = e.target.value; renderSidebarList(); },
    }));

  const scroll = h('div', { class: 'side-scroll', id: 'side-list' });
  const bottom = h('div', { class: 'side-bottom' },
    h('button', { class: 'ghost', title: 'Settings (Ctrl+,)', onclick: () => openSettings() }, '⚙ Settings'),
    h('span', { class: 'grow' }),
    h('button', {
      class: 'icon-btn', title: st.scanning ? 'Looking for terminal sessions…' : 'Find terminal sessions in your home folder',
      disabled: st.scanning, onclick: () => attempt(api('/rescan', {})),
    }, st.scanning ? '⏳' : '⟳'),
    h('button', { class: 'icon-btn', title: 'Light or dark theme', onclick: () => setPref('light_theme', !prefs().light_theme) }, prefs().light_theme ? '☾' : '☀'));
  const focused = document.activeElement && document.activeElement.id === 'search';
  put(side, top, scroll, bottom);
  renderSidebarList(currentPath);
  if (focused) { const input = $('#search'); input.focus(); input.setSelectionRange(input.value.length, input.value.length); }
}

function renderSidebarList(currentPath) {
  const list = $('#side-list');
  if (!list || !S.state) return;
  const st = S.state;
  if (currentPath === undefined) currentPath = chat() ? chat().meta.session_path : null;
  const out = [];

  // Open chats without a session file yet (new or incognito).
  const unsaved = st.chats.filter((meta) => !meta.session_path && (meta.len > 0 || meta.busy));
  if (unsaved.length) {
    out.push(h('div', { class: 'section-head' }, 'Open'));
    for (const meta of unsaved) {
      out.push(h('div', {
        class: 'session app' + (meta.id === S.current ? ' current' : ''),
        onclick: () => selectChat(meta.id),
      },
      meta.busy ? h('span', { class: 'dot', title: 'Working' }) : null,
      h('div', { class: 'grow' },
        h('div', { class: 'title ellipsis' }, (meta.incognito ? '🕶 ' : '') + meta.title),
        h('div', { class: 'sub ellipsis' }, meta.cwd_short)),
      h('div', { class: 'acts' },
        h('button', { class: 'icon-btn', title: 'Close (an incognito chat is gone)', onclick: (e) => { e.stopPropagation(); closeChat(meta.id); } }, '✕'))));
    }
  }

  out.push(h('div', { class: 'section-head' }, 'Projects',
    h('button', { class: 'ghost', onclick: () => openProjectForm(null) }, '＋ New')));
  if (!st.projects.length) out.push(h('div', { class: 'empty-note' }, 'A project is a folder with its own instructions.'));
  for (const project of st.projects) {
    const collapsed = S.collapsed.has(project.path);
    out.push(h('div', { class: 'project-head' },
      h('div', {
        class: 'name ellipsis', title: project.path_short,
        onclick: () => {
          if (collapsed) S.collapsed.delete(project.path); else S.collapsed.add(project.path);
          localStorage.setItem('ene.collapsed', JSON.stringify([...S.collapsed]));
          renderSidebarList();
        },
      }, (collapsed ? '▸ ' : '▾ ') + project.name),
      h('button', { class: 'icon-btn', title: 'New chat in this project', onclick: () => newChat({ cwd: project.path }) }, '＋'),
      h('button', { class: 'icon-btn', title: 'Project settings', onclick: () => openProjectForm(project.index) }, '⚙')));
    if (!collapsed) {
      const members = project.sessions.map((index) => st.sessions[index]).filter(matches).slice(0, 30);
      const children = members.map((session) => sessionRow(session, currentPath, false));
      out.push(h('div', { class: 'project-children' },
        children.length ? children : h('div', { class: 'empty-note' }, 'No chats yet')));
    }
  }

  const wantApp = S.listTab === 'chats';
  const visible = st.sessions.filter((session) => session.app === wantApp).filter(matches).slice(0, 300);
  out.push(h('div', { class: 'tabs' },
    h('button', { class: 'tab' + (wantApp ? ' active' : ''), onclick: () => { S.listTab = 'chats'; S.selected.clear(); renderSidebarList(); } }, 'Chats'),
    h('button', { class: 'tab' + (!wantApp ? ' active' : ''), onclick: () => { S.listTab = 'terminal'; S.selected.clear(); renderSidebarList(); } }, 'Terminal sessions'),
    h('span', { class: 'grow' }),
    h('button', {
      class: 'tab' + (S.selecting ? ' active' : ''), title: 'Select several to delete',
      onclick: () => { S.selecting = !S.selecting; S.selected.clear(); renderSidebarList(); },
    }, S.selecting ? 'Done' : 'Select')));
  if (S.selecting) {
    const all = visible.length && visible.every((session) => S.selected.has(session.path));
    out.push(h('div', { class: 'select-bar' },
      h('button', {
        class: 'ghost', onclick: () => {
          if (all) S.selected.clear(); else visible.forEach((session) => S.selected.add(session.path));
          renderSidebarList();
        },
      }, all ? 'None' : 'All'),
      h('span', { class: 'muted grow' }, S.selected.size + ' selected'),
      h('button', {
        class: 'btn small danger', disabled: !S.selected.size,
        onclick: async () => {
          const paths = [...S.selected];
          if (await confirmDialog(`Delete ${paths.length} chat(s)? Their session files and undo checkpoints are removed.`, 'Delete', true)) {
            await attempt(api('/sessions/delete', { paths }));
            S.selected.clear();
            S.selecting = false;
          }
        },
      }, 'Delete')));
  }
  if (!visible.length) {
    out.push(h('div', { class: 'empty-note' }, S.search ? 'Nothing matches.' : wantApp ? 'Chats you start here are listed here.' : 'Sessions started with ene in a terminal show here. ⟳ below looks for older ones.'));
  }
  for (const session of visible) out.push(sessionRow(session, currentPath, !wantApp));
  put(list, ...out);
}

function sessionRow(session, currentPath, showFolder) {
  const renaming = S.renamingSession === session.path;
  const classes = ['session', session.app ? 'app' : 'term'];
  if (session.path === currentPath) classes.push('current');
  if (renaming) classes.push('renaming');
  let main;
  if (renaming) {
    const input = h('input', { value: session.title, onclick: (e) => e.stopPropagation() });
    const finish = async (save) => {
      S.renamingSession = null;
      if (save && input.value.trim()) await attempt(api('/sessions/rename', { path: session.path, title: input.value }));
      renderSidebarList();
    };
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') finish(true);
      if (e.key === 'Escape') finish(false);
    });
    setTimeout(() => { input.focus(); input.select(); }, 0);
    main = h('div', { class: 'grow' }, input);
  } else {
    main = h('div', { class: 'grow', title: session.workspace_short },
      h('div', { class: 'title ellipsis' }, session.title),
      h('div', { class: 'sub ellipsis' }, showFolder ? `${session.workspace_short} · ${session.when}` : session.when));
  }
  return h('div', { class: classes.join(' '), onclick: () => !renaming && openSession(session.path) },
    S.selecting ? h('input', { type: 'checkbox', checked: S.selected.has(session.path), onclick: (e) => { e.stopPropagation(); openSession(session.path); } }) : null,
    session.busy ? h('span', { class: 'dot', title: 'Working' }) : null,
    main,
    S.selecting ? null : h('div', { class: 'acts' },
      h('button', { class: 'icon-btn', title: 'Rename', onclick: (e) => { e.stopPropagation(); S.renamingSession = session.path; renderSidebarList(); } }, '✎'),
      h('button', {
        class: 'icon-btn', title: 'Delete', onclick: async (e) => {
          e.stopPropagation();
          if (await confirmDialog(`Delete “${session.title}”? Its session file and undo checkpoints are removed.`, 'Delete', true)) {
            await attempt(api('/sessions/delete', { paths: [session.path] }));
          }
        },
      }, '✕')));
}

async function closeChat(id) {
  const meta = S.state.chats.find((m) => m.id === id);
  if (meta && meta.incognito && meta.len && !(await confirmDialog('Close this incognito chat? Nothing of it is kept.', 'Close', true))) return;
  await attempt(api(`/chat/${id}/close`, {}));
}

// ----- header -----------------------------------------------------------

function renderHeader() {
  const header = $('#header');
  const toggle = prefs().sidebar_hidden ? h('button', { class: 'icon-btn', title: 'Show the sidebar (Ctrl+B)', onclick: toggleSidebar }, '☰') : null;
  if (S.screen !== 'chat') {
    put(header, toggle, h('div', { class: 'chat-title' }, S.screen === 'settings' ? 'Settings' : 'Project'));
    return;
  }
  const c = chat();
  if (!c) { put(header, toggle); return; }
  const m = c.meta;
  let title;
  if (S.renamingTitle) {
    const input = h('input', { value: m.title, style: { maxWidth: '360px' } });
    const finish = async (save) => {
      S.renamingTitle = false;
      if (save && input.value.trim() && input.value.trim() !== m.title) await attempt(api(`/chat/${m.id}/rename`, { title: input.value }));
      renderHeader();
    };
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') finish(true);
      if (e.key === 'Escape') finish(false);
    });
    input.addEventListener('blur', () => finish(true));
    setTimeout(() => { input.focus(); input.select(); }, 0);
    title = input;
  } else {
    title = h('div', { class: 'chat-title ellipsis', title: 'Rename (click)', onclick: () => { S.renamingTitle = true; renderHeader(); } }, m.title);
  }
  const models = (S.state && S.state.models) || [];
  const modelValue = m.model || m.active_model || (S.state && S.state.default_model) || '';
  const modelInput = h('input', {
    type: 'text', class: 'model-input', list: 'model-list', value: modelValue, placeholder: 'Model', title: 'Model for this chat: type to filter',
    onchange: (e) => { if (e.target.value.trim()) attempt(api(`/chat/${m.id}/model`, { choice: e.target.value })); },
    onkeydown: (e) => { if (e.key === 'Enter') e.target.blur(); },
    onfocus: (e) => e.target.select(),
  });
  const datalist = h('datalist', { id: 'model-list' }, models.map((model) => h('option', { value: model })));
  let meter = null;
  if (m.context && m.context.window && m.context.tokens) {
    const pct = Math.min(100, Math.round((m.context.tokens / m.context.window) * 100));
    meter = h('span', { class: 'meter' + (pct > 80 ? ' warn' : ''), title: `${m.context.tokens.toLocaleString()} of ${m.context.window.toLocaleString()} tokens of context` },
      h('span', { class: 'bar' }, h('i', { style: { width: Math.max(pct, 1) + '%' } })), pct < 1 ? '<1%' : pct + '%');
  } else if (m.context && m.context.tokens) {
    meter = h('span', { class: 'meter' }, `${m.context.tokens.toLocaleString()} tokens`);
  }
  let usage = null;
  if (m.usage) {
    const short = (n) => (n < 1000 ? String(n) : n < 1e6 ? (n / 1000).toFixed(n < 1e4 ? 1 : 0) + 'k' : (n / 1e6).toFixed(1) + 'M');
    const all = m.usage.input + m.usage.cached;
    usage = h('span', {
      class: 'meter',
      title: `Tokens used since this chat was opened: ${all.toLocaleString()} read (${m.usage.cached.toLocaleString()} from the cache), ${m.usage.output.toLocaleString()} written`,
    }, `↑${short(all)} ↓${short(m.usage.output)}`);
  }
  put(header, 
    toggle, title,
    m.incognito ? h('span', { class: 'chip incognito', title: 'Nothing is saved' }, '🕶 Incognito') : null,
    m.project ? h('span', { class: 'chip project' }, '▣ ' + m.project) : null,
    h('button', {
      class: 'chip', disabled: m.folder_locked, title: m.folder_locked ? `Working folder: ${m.cwd}` : 'Choose the working folder',
      onclick: async () => {
        const folder = await pickPath({ start: m.cwd, title: 'Working folder for this chat' });
        if (folder) attempt(api(`/chat/${m.id}/cwd`, { path: folder }));
      },
    }, '📁 ', h('span', { class: 'ellipsis' }, m.cwd_short)),
    h('span', { class: 'grow' }),
    meter, usage, modelInput, datalist,
    m.running || m.len ? h('button', { class: 'icon-btn', title: 'Close this chat (ends its agent; the saved chat stays in the sidebar)', onclick: () => closeChat(m.id) }, '✕') : null);
}

// ----- messages ---------------------------------------------------------

function renderView() {
  const view = $('#view');
  if (S.screen === 'settings') { put(view, settingsPage()); return; }
  if (S.screen === 'project') { put(view, projectPage()); return; }
  put(view, h('div', { id: 'messages' }));
  renderMessages();
}

function renderMessages() {
  const box = $('#messages');
  if (!box) return;
  const c = chat();
  if (!c) { put(box); return; }
  if (!c.items.length) {
    put(box, welcome(c));
    return;
  }
  const nodes = c.items.map((item, index) => itemNode(item, index, c));
  put(box, ...nodes, typingNode(c));
}

function welcome(c) {
  const p = prefs();
  return h('div', { class: 'welcome' },
    h('h1', {}, c.meta.incognito ? 'Incognito chat' : 'What should ene do?'),
    h('div', {}, c.meta.incognito ? 'Nothing from this chat is saved.' : `Working in ${c.meta.cwd_short}. Same tools, settings and sessions as ene in the terminal.`),
    h('div', { class: 'row' },
      h('span', { class: 'muted' }, h('kbd', {}, 'Enter'), ' send · ', h('kbd', {}, 'Shift+Enter'), ' new line · ', h('kbd', {}, 'Ctrl+B'), ' sidebar · ', h('kbd', {}, 'Alt+N'), ' new chat')),
    p && !c.meta.folder_locked ? h('div', { class: 'row' },
      h('button', { class: 'btn', onclick: () => $('#header .chip:not(.incognito):not(.project)')?.click() }, '📁 Choose another folder')) : null);
}

function typingNode(c) {
  const last = c.items[c.items.length - 1];
  const show = c.meta.busy && !(last && last.kind === 'assistant') && !c.meta.pending;
  return h('div', { id: 'typing', class: show ? '' : 'hidden' }, h('span', { class: 'typing' }, h('i'), h('i'), h('i')));
}

function refreshTail() {
  const c = chat();
  if (!c) return;
  const old = $('#typing');
  if (old) old.replaceWith(typingNode(c));
  // Retry buttons depend on busy.
  for (let index = Math.max(0, c.items.length - 3); index < c.items.length; index++) updateItem(index, true);
}

function nearBottom() {
  const view = $('#view');
  return view.scrollHeight - view.scrollTop - view.clientHeight < 120;
}

function scrollToBottom(force) {
  const view = $('#view');
  if (force || nearBottom()) requestAnimationFrame(() => { view.scrollTop = view.scrollHeight; });
}

function updateItem(index, quiet) {
  const box = $('#messages');
  const c = chat();
  if (!box || !c) return;
  if (box.querySelector('.welcome')) { renderMessages(); scrollToBottom(true); return; }
  const stick = nearBottom();
  const node = itemNode(c.items[index], index, c);
  const old = box.querySelector(`[data-index="${index}"]`);
  if (old) {
    old.replaceWith(node);
  } else {
    const typing = $('#typing');
    box.insertBefore(node, typing);
  }
  if (!quiet) {
    const t = $('#typing');
    if (t) t.replaceWith(typingNode(c));
  }
  if (stick) scrollToBottom(true);
}

function lastIndexOf(c, kind) {
  for (let index = c.items.length - 1; index >= 0; index--) if (c.items[index].kind === kind) return index;
  return -1;
}

function itemNode(item, index, c) {
  const key = c.meta.id + ':' + index;
  const node = (() => {
    switch (item.kind) {
      case 'user': return userNode(item, index, c);
      case 'assistant': return assistantNode(item, index, c);
      case 'thinking': {
        const open = key in S.open ? S.open[key] : !!prefs().show_thinking;
        const details = h('details', { class: 'thinking', open },
          h('summary', {}, 'Thinking'),
          h('div', { class: 'thought' }, item.text));
        details.addEventListener('toggle', () => { S.open[key] = details.open; });
        return details;
      }
      case 'tool': return toolNode(item, key);
      case 'notice': return h('div', { class: 'notice' }, item.text);
      case 'error': {
        const retry = index === c.items.length - 1 && !c.meta.busy;
        return h('div', {}, h('div', { class: 'error-box' }, item.text),
          retry ? h('div', { class: 'actions always' }, h('button', { class: 'ghost', onclick: () => retryChat() }, '↻ Retry')) : null);
      }
      default: return h('div', { class: 'notice' }, JSON.stringify(item));
    }
  })();
  node.dataset.index = index;
  return node;
}

const ATTACHED = /^\[Attached file: (.+)\]$/;

function userNode(item, index, c) {
  const files = [];
  const lines = [];
  for (const line of item.text.split('\n')) {
    const match = line.trim().match(ATTACHED);
    if (match) files.push(match[1]); else lines.push(line);
  }
  const text = lines.join('\n').trim();
  const attachments = files.length ? h('div', { class: 'attachments' }, files.map((path) => isImage(path)
    ? h('span', { class: 'attachment' }, h('img', { src: fileUrl(path), alt: path, title: path, onclick: () => lightbox(fileUrl(path), path) }))
    : h('a', { class: 'attachment', href: fileUrl(path), target: '_blank', rel: 'noopener', title: path }, '📎 ' + path.split('/').pop()))) : null;
  const busy = c.meta.busy;
  return h('div', { class: 'msg-user' },
    attachments,
    text ? h('div', { class: 'bubble' }, text) : null,
    h('div', { class: 'actions' },
      h('button', { class: 'ghost', onclick: () => copy(item.text) }, 'Copy'),
      h('button', {
        class: 'ghost', disabled: busy,
        title: busy ? 'Wait for the reply, or stop it' : 'Change this message and send it again; the replies after it are replaced',
        onclick: () => startEdit(index, item.text),
      }, 'Edit')));
}

function assistantNode(item, index, c) {
  const isLast = index === lastIndexOf(c, 'assistant') && !c.meta.busy && index >= lastIndexOf(c, 'user');
  return h('div', { class: 'msg-assistant' },
    h('div', { class: 'md', html: item.html }),
    h('div', { class: 'actions' + (isLast ? ' always' : '') },
      h('button', { class: 'ghost', onclick: () => copy(item.text) }, 'Copy'),
      isLast ? h('button', { class: 'ghost', title: 'Send the last message again', onclick: () => retryChat() }, '↻ Retry') : null));
}

function lineClass(line) {
  const lower = line.toLowerCase();
  if (line.startsWith('+++') || line.startsWith('---')) return 'l-head';
  if (line.startsWith('+')) return 'l-add';
  if (line.startsWith('-')) return 'l-del';
  if (line.startsWith('@@')) return 'l-hunk';
  if (line.startsWith('[exit code 0]')) return 'l-ok';
  if (line.startsWith('[exit code') || line.startsWith('[stderr]')) return 'l-exit';
  if (line.startsWith('[ene]') || line.startsWith('[sandbox]')) return 'l-ene';
  if (lower.includes('error') || lower.startsWith('!!!')) return 'l-err';
  if (lower.includes('warning')) return 'l-warn';
  return '';
}

function coloredOutput(text, isError, limit = 2000) {
  const lines = text.split('\n');
  const pre = h('pre', { class: 'out' + (isError ? ' error' : '') });
  const fill = (count) => {
    const frag = document.createDocumentFragment();
    for (const line of lines.slice(0, count)) {
      const cls = lineClass(line);
      frag.append(cls ? h('span', { class: cls }, line) : document.createTextNode(line), '\n');
    }
    put(pre, frag);
    if (lines.length > count) {
      pre.append(h('button', { class: 'ghost', onclick: () => fill(lines.length) }, `Show ${lines.length - count} more lines`));
    }
  };
  fill(limit);
  return pre;
}

function toolNode(item, key) {
  const running = item.output === null || item.output === undefined;
  const state = running ? 'running' : item.is_error ? 'failed' : 'done';
  const open = key in S.open ? S.open[key] : !!item.is_error;
  const details = h('details', { class: 'tool', open },
    h('summary', {},
      h('span', { class: 'arrow' }),
      h('span', { class: 'tname' }, item.name),
      h('span', { class: 'tsum' }, item.summary || ''),
      h('span', { class: 'state ' + state }, state)));
  const fillBody = () => {
    if (details.querySelector('.tool-body')) return;
    let input = item.input;
    try { input = JSON.stringify(JSON.parse(item.input), null, 2); } catch { /* as it came */ }
    const output = running ? 'running…' : item.output;
    details.append(h('div', { class: 'tool-body' },
      h('div', { class: 'label' }, 'Output', h('button', { class: 'ghost', onclick: () => copy(output) }, 'Copy')),
      coloredOutput(output, item.is_error),
      h('details', {}, h('summary', { class: 'label', style: { cursor: 'pointer' } }, 'Input'),
        h('pre', { class: 'out' }, input))));
  };
  if (open) fillBody();
  details.addEventListener('toggle', () => { S.open[key] = details.open; if (details.open) fillBody(); });
  return details;
}

// ----- footer: pending requests, background jobs, composer ---------------

function renderFooter() {
  const footer = $('#footer');
  if (S.screen !== 'chat') { put(footer); return; }
  const c = chat();
  if (!c) { put(footer); return; }
  const m = c.meta;
  const parts = [];

  if (m.progress && m.progress.total) {
    const pct = Math.min(100, Math.round((m.progress.done / m.progress.total) * 100));
    parts.push(h('div', { class: 'progress' },
      `Reading the prompt: ${m.progress.done.toLocaleString()} / ${m.progress.total.toLocaleString()} tokens`,
      h('div', { class: 'bar' }, h('i', { style: { width: pct + '%' } }))));
  }
  if (m.background && m.background.length) {
    parts.push(h('div', { class: 'card bg-bar' },
      h('div', { class: 'row', style: { marginTop: 0 } }, h('b', {}, '⚙ Running in the background'), h('span', { class: 'grow' }),
        m.background.length > 1 ? h('button', { class: 'btn small', onclick: () => attempt(api(`/chat/${m.id}/stop_background`, { job: null })) }, 'Stop all') : null),
      m.background.map((job) => h('div', { class: 'job' },
        h('span', { class: 'mono grow ellipsis', title: job.command }, job.command),
        h('button', { class: 'btn small', onclick: () => attempt(api(`/chat/${m.id}/stop_background`, { job: job.id })) }, 'Stop')))));
  }
  if (m.pending) parts.push(pendingCard(m));
  if (S.editing && S.editing.chat === m.id) {
    parts.push(h('div', { class: 'editing-bar' }, '✎ Editing a message: sending replaces it and every reply after it.',
      h('button', { class: 'ghost', onclick: cancelEdit }, 'Cancel')));
  }
  parts.push(composer(c));
  parts.push(h('div', { class: 'composer-hint' }, m.busy ? 'ene is working. A message sent now is read before its next step.' : '\u00a0'));
  const hadFocus = document.activeElement && document.activeElement.id === 'composer';
  const old = $('#composer');
  const selection = old ? [old.selectionStart, old.selectionEnd] : null;
  put(footer, h('div', { class: 'footer-inner' }, parts));
  const area = $('#composer');
  autosize(area);
  if (hadFocus) {
    area.focus();
    if (selection) area.setSelectionRange(selection[0], selection[1]);
  }
}

function pendingCard(m) {
  const p = m.pending;
  if (p.kind === 'permission') {
    const decide = (decision) => attempt(api(`/chat/${m.id}/decide`, { request: p.id, decision }));
    return h('div', { class: 'card ask' },
      h('h4', {}, `ene wants to use ${p.tool}`),
      p.command ? h('pre', {}, p.command) : null,
      (p.deletes || []).map((path) => h('div', {}, h('b', {}, `Deletes ${path}`))),
      p.reason ? h('div', { class: 'muted', style: { fontSize: '0.86em' } }, p.reason) : null,
      h('div', { class: 'row' },
        h('button', { class: 'btn primary', onclick: () => decide('allow') }, p.yes_lasts ? 'Allow for this chat' : 'Allow once'),
        p.yes_lasts ? null : h('button', { class: 'btn', title: `For the rest of this chat: ${p.scope || p.tool}`, onclick: () => decide('always') }, 'Always allow'),
        h('button', { class: 'btn danger', onclick: () => decide('deny') }, 'Deny')));
  }
  const reply = (text) => attempt(api(`/chat/${m.id}/answer`, { request: p.id, text }));
  const input = h('input', { placeholder: 'Or type an answer…', onkeydown: (e) => { if (e.key === 'Enter' && e.target.value.trim()) reply(e.target.value); } });
  return h('div', { class: 'card ask' },
    h('h4', {}, p.question || 'ene has a question'),
    p.options && p.options.length ? h('div', { class: 'row' }, p.options.map((option, index) =>
      h('button', { class: 'btn' + (index === 0 ? ' primary' : ''), onclick: () => reply(option) }, option))) : null,
    h('div', { class: 'row' }, h('div', { class: 'grow' }, input),
      h('button', { class: 'btn', onclick: () => input.value.trim() && reply(input.value) }, 'Send')));
}

function composer(c) {
  const m = c.meta;
  const area = h('textarea', {
    id: 'composer', rows: '1',
    placeholder: m.busy ? 'Add to what ene is doing…' : 'Message ene (Enter to send, Shift+Enter for a new line; /commands work too)',
    oninput: (e) => { autosize(e.target); S.drafts[m.id] = e.target.value; },
    onkeydown: (e) => {
      if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(); }
      if (e.key === 'Escape' && S.editing) cancelEdit();
      if (e.key === 'ArrowUp' && !e.target.value && !m.busy) {
        const index = lastIndexOf(c, 'user');
        if (index >= 0) { e.preventDefault(); startEdit(index, c.items[index].text); }
      }
    },
    onpaste: (e) => {
      const files = [...(e.clipboardData?.files || [])];
      if (files.length) { e.preventDefault(); uploadFiles(files); }
    },
  });
  area.value = S.drafts[m.id] || '';
  const fileInput = h('input', { type: 'file', multiple: true, class: 'hidden', onchange: (e) => { uploadFiles([...e.target.files]); e.target.value = ''; } });
  const box = h('div', { class: 'composer' },
    h('button', { class: 'icon-btn', title: 'Attach files (or paste / drop them here)', onclick: () => fileInput.click() }, '📎'),
    fileInput,
    area,
    m.busy ? h('button', { class: 'btn danger', title: 'Stop the reply and any command it runs', onclick: () => attempt(api(`/chat/${m.id}/stop`, {})) }, '■ Stop') : null,
    h('button', { class: 'btn primary', title: 'Send (Enter)', onclick: send }, m.busy ? 'Queue' : 'Send'));
  box.addEventListener('dragover', (e) => { e.preventDefault(); box.classList.add('drop'); });
  box.addEventListener('dragleave', () => box.classList.remove('drop'));
  box.addEventListener('drop', (e) => {
    e.preventDefault();
    box.classList.remove('drop');
    const files = [...(e.dataTransfer?.files || [])];
    if (files.length) uploadFiles(files);
  });
  return box;
}

function autosize(area) {
  if (!area) return;
  area.style.height = 'auto';
  area.style.height = Math.min(area.scrollHeight, window.innerHeight * 0.4) + 'px';
}

function saveDraft() {
  const area = $('#composer');
  if (area && S.current !== null) S.drafts[S.current] = area.value;
}

function focusComposer() {
  const area = $('#composer');
  if (area && window.innerWidth > 820) area.focus();
}

async function uploadFiles(files) {
  const c = chat();
  if (!c) return;
  const lines = [];
  for (const file of files) {
    try {
      const response = await fetch('/api/upload?name=' + encodeURIComponent(file.name || 'pasted.png'), {
        method: 'POST', headers: { 'X-Ene': '1', 'Content-Type': 'application/octet-stream' }, body: file,
      });
      const data = await response.json();
      if (!response.ok || !data.ok) throw new Error(data.error || response.statusText);
      lines.push(`[Attached file: ${data.path}]`);
    } catch (error) {
      toast(`Could not attach ${file.name}: ${error.message}`, false);
    }
  }
  if (!lines.length) return;
  const area = $('#composer');
  let text = (area ? area.value : S.drafts[c.meta.id] || '').replace(/\s+$/, '');
  text = (text ? text + '\n' : '') + lines.join('\n') + '\n';
  S.drafts[c.meta.id] = text;
  if (area) { area.value = text; autosize(area); area.focus(); }
}

async function send() {
  const c = chat();
  const area = $('#composer');
  if (!c || !area) return;
  const text = area.value.trim();
  if (!text) return;
  const edit = S.editing && S.editing.chat === c.meta.id ? S.editing.index : null;
  askNotificationPermission();
  const result = await attempt(api(`/chat/${c.meta.id}/send`, { text, edit }));
  if (result) {
    S.drafts[c.meta.id] = '';
    S.editing = null;
    const now = $('#composer');
    if (now) { now.value = ''; autosize(now); }
    renderFooter();
    scrollToBottom(true);
  }
}

function retryChat() {
  const c = chat();
  if (c) attempt(api(`/chat/${c.meta.id}/retry`, {}));
}

function startEdit(index, text) {
  const c = chat();
  if (!c || c.meta.busy) return;
  S.editing = { chat: c.meta.id, index };
  S.drafts[c.meta.id] = text;
  renderFooter();
  const area = $('#composer');
  area.focus();
  area.setSelectionRange(area.value.length, area.value.length);
}

function cancelEdit() {
  const c = chat();
  S.editing = null;
  if (c) S.drafts[c.meta.id] = '';
  renderFooter();
}

// ----- modals -----------------------------------------------------------

function modal(title, body, buttons, onClose) {
  const root = $('#modal-root');
  const back = h('div', { class: 'modal-back' });
  const close = (value) => { back.remove(); onClose(value); document.removeEventListener('keydown', onKey, true); };
  const onKey = (e) => { if (e.key === 'Escape') { e.stopPropagation(); close(null); } };
  document.addEventListener('keydown', onKey, true);
  back.addEventListener('mousedown', (e) => { if (e.target === back) close(null); });
  back.append(h('div', { class: 'modal', role: 'dialog' },
    h('header', {}, title),
    h('div', { class: 'body' }, body),
    h('footer', {}, buttons(close))));
  root.append(back);
  return close;
}

function confirmDialog(text, okLabel = 'OK', danger = false) {
  return new Promise((resolve) => {
    modal('Are you sure?', h('p', {}, text), (close) => {
      const ok = h('button', { class: 'btn ' + (danger ? 'danger solid' : 'primary'), onclick: () => close(true) }, okLabel);
      setTimeout(() => ok.focus(), 0);
      return [h('button', { class: 'btn', onclick: () => close(false) }, 'Cancel'), ok];
    }, (value) => resolve(!!value));
  });
}

/** A folder (or, with files, a file) on the machine ene runs on. */
function pickPath({ start, title = 'Choose a folder', files = false } = {}) {
  return new Promise((resolve) => {
    let current = start || '';
    let hidden = false;
    const pathInput = h('input', { class: 'mono', onkeydown: (e) => { if (e.key === 'Enter') load(pathInput.value); } });
    const list = h('div', { class: 'picker-list' });
    const load = async (path) => {
      try {
        const data = await api('/dirs?path=' + encodeURIComponent(path || '') + (hidden ? '&hidden=1' : ''));
        current = data.path;
        pathInput.value = data.path;
        const rows = [];
        if (data.parent) rows.push(h('div', { class: 'picker-item', onclick: () => load(data.parent) }, '⬑ ..'));
        for (const dir of data.dirs) rows.push(h('div', { class: 'picker-item', onclick: () => load(data.path.replace(/\/$/, '') + '/' + dir) }, '📁 ' + dir));
        if (files) for (const file of data.files) rows.push(h('div', { class: 'picker-item file', onclick: () => close(data.path.replace(/\/$/, '') + '/' + file) }, '📄 ' + file));
        if (!rows.length) rows.push(h('div', { class: 'empty-note' }, 'Empty'));
        put(list, ...rows);
      } catch (error) {
        toast(error.message, false);
      }
    };
    const body = h('div', {},
      h('div', { class: 'inline-field' }, pathInput,
        h('button', { class: 'btn', title: 'Home folder', onclick: () => load('~') }, '~')),
      list,
      h('label', { class: 'row muted', style: { fontSize: '0.84em', marginBottom: '6px' } },
        h('input', { type: 'checkbox', onchange: (e) => { hidden = e.target.checked; load(current); } }), 'Show hidden'));
    const close = modal(title, body, (done) => [
      h('button', { class: 'btn', onclick: () => done(null) }, 'Cancel'),
      files ? null : h('button', { class: 'btn primary', onclick: () => done(pathInput.value || current) }, 'Choose this folder'),
    ], resolve);
    load(current);
  });
}

function lightbox(src, name, diagram) {
  const box = h('div', { class: 'lightbox' + (diagram ? ' diagram' : '') });
  const close = () => { box.remove(); document.removeEventListener('keydown', onKey, true); };
  const onKey = (e) => { if (e.key === 'Escape') { e.stopPropagation(); close(); } };
  document.addEventListener('keydown', onKey, true);
  const local = src.startsWith('/api/file?');
  box.append(h('img', { src, alt: name || '' }),
    h('div', { class: 'row' },
      local ? h('a', { class: 'btn', href: src + '&download=1' }, 'Download') : null,
      !src.startsWith('data:') ? h('a', { class: 'btn', href: src, target: '_blank', rel: 'noopener' }, 'Open in new tab') : null,
      h('button', { class: 'btn', onclick: close }, 'Close')));
  box.addEventListener('click', (e) => { if (e.target === box) close(); });
  document.body.append(box);
}

// ----- projects ---------------------------------------------------------

async function openProjectForm(index) {
  saveDraft();
  const project = index === null ? null : S.state.projects.find((p) => p.index === index);
  S.project = { index, name: project ? project.name : '', path: project ? project.path : (chat() ? chat().meta.cwd : ''), instructions: '', error: null };
  if (project) {
    const data = await attempt(api(`/projects/${index}/instructions`));
    if (data) S.project.instructions = data.instructions;
  }
  S.screen = 'project';
  render();
}

function projectPage() {
  const f = S.project;
  const name = h('input', { value: f.name, placeholder: 'My project', oninput: (e) => { f.name = e.target.value; } });
  const path = h('input', { class: 'mono', value: f.path, placeholder: '~/ws/my-project', oninput: (e) => { f.path = e.target.value; } });
  const instructions = h('textarea', { rows: '12', placeholder: 'How ene should work in this folder: conventions, commands, what to avoid…', oninput: (e) => { f.instructions = e.target.value; } });
  instructions.value = f.instructions;
  const save = async () => {
    try {
      const result = await api('/projects/save', { index: f.index, name: f.name, path: f.path, instructions: f.instructions });
      toast(f.index === null ? `Created ${f.name}` : 'Saved', true);
      S.screen = 'chat';
      if (result.id) await selectChat(result.id); else render();
    } catch (error) {
      f.error = error.message;
      renderView();
    }
  };
  return h('div', { class: 'page' },
    h('h2', {}, f.index === null ? 'New project' : 'Project settings'),
    h('div', { class: 'muted' }, 'A project is a folder with its own instructions. ene follows them in that folder, from the terminal too.'),
    f.error ? h('div', { class: 'banner bad' }, f.error) : null,
    h('label', { class: 'field' }, 'Name'), name,
    h('label', { class: 'field' }, 'Folder'),
    h('div', { class: 'inline-field' }, path,
      h('button', {
        class: 'btn', onclick: async () => {
          const folder = await pickPath({ start: f.path || '~', title: 'Project folder' });
          if (folder) {
            f.path = folder;
            if (!f.name.trim()) f.name = folder.split('/').filter(Boolean).pop() || '';
            renderView();
          }
        },
      }, 'Browse…')),
    h('div', { class: 'hint' }, 'Created if it does not exist.'),
    h('label', { class: 'field' }, 'Instructions'), instructions,
    h('div', { class: 'hint' }, 'Saved to <folder>/.ene/instructions.md.'),
    h('div', { class: 'form-actions' },
      h('button', { class: 'btn primary', onclick: save }, f.index === null ? 'Create project' : 'Save'),
      h('button', { class: 'btn', onclick: () => { S.screen = 'chat'; render(); } }, 'Cancel'),
      h('span', { class: 'grow' }),
      f.index !== null ? h('button', {
        class: 'btn danger', onclick: async () => {
          if (await confirmDialog(`Remove the project ${f.name}? Its folder, files and chats stay.`, 'Remove', true)) {
            if (await attempt(api('/projects/delete', { index: f.index }))) { S.screen = 'chat'; render(); }
          }
        },
      }, 'Remove project') : null));
}

// ----- settings ---------------------------------------------------------

const SETTINGS_TABS = [['general', 'General'], ['skills', 'Skills'], ['mcp', 'MCP servers'], ['tools', 'Tools'], ['tasks', 'Scheduled tasks'], ['keys', 'Keyboard']];

function settingsPage() {
  const tab = S.settingsTab;
  const body = !S.settings && tab !== 'general' && tab !== 'keys'
    ? h('div', { class: 'muted' }, 'Loading…')
    : ({ general: generalSettings, skills: skillSettings, mcp: mcpSettings, tools: toolSettings, tasks: taskSettings, keys: keySettings }[tab])();
  return h('div', { class: 'page' },
    h('div', { class: 'row' }, h('h2', { class: 'grow' }, 'Settings'),
      h('button', { class: 'btn', onclick: () => { S.screen = 'chat'; render(); } }, 'Done')),
    h('div', { class: 'settings-tabs' }, SETTINGS_TABS.map(([key, label]) =>
      h('button', { class: 'tab' + (tab === key ? ' active' : ''), onclick: () => { S.settingsTab = key; S.settingsNotice = null; loadSettings(); renderView(); } }, label))),
    S.settingsNotice ? h('div', { class: 'banner ' + (S.settingsNotice.ok ? 'ok' : 'bad') }, S.settingsNotice.text) : null,
    body);
}

function settingsResult(promise, reload = true) {
  return promise.then((result) => {
    S.settingsNotice = result && result.message ? { ok: true, text: result.message } : null;
    if (reload) loadSettings(); else renderView();
    return result;
  }).catch((error) => {
    S.settingsNotice = { ok: false, text: error.message };
    renderView();
    return null;
  });
}

function switchRow(title, detail, checked, onchange) {
  return h('div', { class: 'setting' },
    h('div', { class: 'text' }, h('b', {}, title), h('span', {}, detail)),
    h('label', { class: 'switch' }, h('input', { type: 'checkbox', checked, onchange: (e) => onchange(e.target.checked) }), h('span')));
}

function generalSettings() {
  const p = prefs();
  const folder = h('input', { class: 'mono', value: p.default_cwd_short || '' });
  const size = h('span', { class: 'muted' }, (p.text_size || 15) + ' px');
  return h('div', {},
    h('div', { class: 'setting' },
      h('div', { class: 'text' }, h('b', {}, 'Default folder'), h('span', {}, 'Where new chats start.')),
      h('div', { class: 'inline-field', style: { width: '340px' } }, folder,
        h('button', { class: 'btn', onclick: async () => {
          const chosen = await pickPath({ start: p.default_cwd, title: 'Default folder for new chats' });
          if (chosen) { await setPref('default_cwd', chosen); await loadState(); renderView(); }
        } }, 'Browse…'),
        h('button', { class: 'btn', onclick: async () => { await setPref('default_cwd', folder.value); await loadState(); renderView(); } }, 'Set'))),
    switchRow('Light theme', 'Solarized light instead of dark.', p.light_theme, (on) => setPref('light_theme', on).then(renderView)),
    h('div', { class: 'setting' },
      h('div', { class: 'text' }, h('b', {}, 'Text size'), h('span', {}, 'Messages and the interface.')),
      h('input', { type: 'range', min: '12', max: '20', value: String(p.text_size || 15), oninput: (e) => {
        size.textContent = e.target.value + ' px';
        document.documentElement.style.setProperty('--text-size', e.target.value + 'px');
      }, onchange: (e) => setPref('text_size', Number(e.target.value)) }), size),
    switchRow('Notifications', 'When a reply is ready, or ene needs your approval, while this tab is in the background.', p.notify_done, (on) => {
      if (on) askNotificationPermission();
      setPref('notify_done', on);
    }),
    switchRow('Show thinking', 'Show the model’s thinking expanded.', p.show_thinking, (on) => setPref('show_thinking', on).then(() => { S.open = {}; })),
    switchRow('Run scheduled tasks while ene --web is not running', 'Installs a systemd user timer that runs due tasks every minute (ene --run-due-tasks).', p.run_when_closed, (on) => setPref('run_when_closed', on).then(loadState)),
    h('div', { class: 'setting' },
      h('div', { class: 'text' }, h('b', {}, 'Terminal sessions'), h('span', {}, 'Look through your home folder for sessions started with ene in a terminal.')),
      h('button', { class: 'btn', disabled: S.state && S.state.scanning, onclick: () => attempt(api('/rescan', {})) }, S.state && S.state.scanning ? 'Looking…' : 'Find sessions')),
    h('div', { class: 'setting' },
      h('div', { class: 'text' }, h('b', {}, 'Stop ene web'), h('span', {}, 'Ends every chat’s agent and stops the server (like Ctrl+C in its terminal).')),
      h('button', { class: 'btn danger', onclick: async () => {
        if (await confirmDialog('Stop ene web? Every chat’s agent ends; saved chats stay.', 'Stop', true)) {
          await attempt(api('/quit', {}));
          put(document.body, h('div', { class: 'welcome' }, h('h1', {}, 'ene web stopped'), h('div', {}, 'Start it again with ene --web.')));
        }
      } }, 'Stop server')));
}

function skillSettings() {
  const st = S.settings;
  const source = h('input', { class: 'mono', placeholder: 'A folder, SKILL.md, .zip/.skill archive or git URL' });
  let installing = false;
  const install = h('button', { class: 'btn primary', onclick: async () => {
    if (installing || !source.value.trim()) return;
    installing = true;
    install.disabled = true;
    install.textContent = 'Installing…';
    await settingsResult(api('/skills/install', { source: source.value }));
  } }, 'Install');
  return h('div', {},
    h('div', { class: 'muted' }, `Installed into ${st.skills_dir}. ene offers them in every chat.`),
    h('div', { class: 'form-box' },
      h('label', { class: 'field' }, 'Install a skill'),
      h('div', { class: 'inline-field' }, source,
        h('button', { class: 'btn', onclick: async () => { const p = await pickPath({ start: '~', title: 'Skill folder' }); if (p) source.value = p; } }, 'Folder…'),
        h('button', { class: 'btn', onclick: async () => { const p = await pickPath({ start: '~', title: 'Skill file', files: true }); if (p) source.value = p; } }, 'File…'),
        install)),
    h('h3', {}, `Installed (${st.skills.length})`),
    st.skills.length ? st.skills.map((skill) => h('div', { class: 'list-row' },
      h('div', { class: 'text' }, h('b', {}, skill.name), h('div', { class: 'desc' }, skill.description || ''), h('div', { class: 'desc mono' }, skill.dir_short)),
      h('button', { class: 'btn small', title: 'Open the folder on this computer', onclick: () => attempt(api('/open', { path: skill.dir })) }, 'Open'),
      h('button', { class: 'btn small danger', onclick: async () => {
        if (await confirmDialog(`Remove the skill ${skill.name}? Its folder is deleted.`, 'Remove', true)) settingsResult(api('/skills/delete', { path: skill.dir }));
      } }, 'Remove'))) : h('div', { class: 'muted' }, 'No skills installed.'));
}

function mcpSettings() {
  const st = S.settings;
  const name = h('input', { placeholder: 'github' });
  const target = h('input', { class: 'mono', placeholder: 'npx -y @modelcontextprotocol/server-github   or   https://…' });
  const env = h('textarea', { class: 'mono', rows: '3', placeholder: 'GITHUB_TOKEN=…   (one KEY=value per line)' });
  return h('div', {},
    h('div', { class: 'muted' }, 'Saved in ~/.ene/settings.json. New chats connect to them.'),
    h('h3', {}, `Servers (${st.mcp.length})`),
    st.mcp.length ? st.mcp.map((server) => h('div', { class: 'list-row' },
      h('div', { class: 'text' }, h('b', {}, server.name, server.remote ? h('span', { class: 'muted' }, ' · remote') : null), h('div', { class: 'desc mono' }, server.summary)),
      h('button', { class: 'btn small danger', onclick: async () => {
        if (await confirmDialog(`Remove the MCP server ${server.name}?`, 'Remove', true)) settingsResult(api('/mcp/remove', { name: server.name }));
      } }, 'Remove'))) : h('div', { class: 'muted' }, 'No MCP servers.'),
    h('div', { class: 'form-box' },
      h('label', { class: 'field' }, 'Name'), name,
      h('label', { class: 'field' }, 'Command line or URL'), target,
      h('label', { class: 'field' }, 'Environment'), env,
      h('div', { class: 'form-actions' }, h('button', { class: 'btn primary', onclick: () => settingsResult(api('/mcp/add', { name: name.value, target: target.value, env: env.value })) }, 'Add server'))));
}

function toolSettings() {
  const st = S.settings;
  return h('div', {},
    h('div', { class: 'muted' }, 'Tools turned off here are never offered to the model, in the app or the terminal.'),
    st.tools.map((tool) => switchRow(tool.name, tool.description, tool.enabled,
      (on) => settingsResult(api('/tools/toggle', { tool: tool.name, enabled: on })))));
}

function taskSettings() {
  const st = S.settings;
  const name = h('input', { placeholder: 'Morning summary' });
  const schedule = h('input', { class: 'mono', value: '0 9 * * *' });
  const presets = h('select', { onchange: (e) => { if (e.target.value) schedule.value = e.target.value; } },
    h('option', { value: '' }, 'Presets…'),
    h('option', { value: '0 9 * * *' }, 'Every day at 9:00'),
    h('option', { value: '0 9 * * 1-5' }, 'Weekdays at 9:00'),
    h('option', { value: '@hourly' }, 'Every hour'),
    h('option', { value: '*/15 * * * *' }, 'Every 15 minutes'),
    h('option', { value: '0 18 * * 5' }, 'Fridays at 18:00'));
  const folder = h('input', { class: 'mono', placeholder: prefs().default_cwd_short || '~' });
  const prompt = h('textarea', { rows: '4', placeholder: 'What ene should do each time' });
  return h('div', {},
    h('div', { class: 'muted' }, 'Each run starts a new chat while ene --web is running (or also when it is not, with the timer in General).'),
    h('h3', {}, `Tasks (${st.tasks.length})`),
    st.tasks.length ? st.tasks.map((task) => h('div', { class: 'list-row' },
      h('label', { class: 'switch', title: task.enabled ? 'On' : 'Off' }, h('input', { type: 'checkbox', checked: task.enabled, onchange: (e) => settingsResult(api('/tasks/toggle', { index: task.index, enabled: e.target.checked })) }), h('span')),
      h('div', { class: 'text' }, h('b', {}, task.name), h('div', { class: 'desc' }, h('span', { class: 'mono' }, task.schedule), ` · ${task.folder_short}`, task.last_run ? ` · last run ${task.last_run}` : ''),
        h('div', { class: 'desc' }, task.prompt)),
      h('button', { class: 'btn small', onclick: async () => {
        const result = await settingsResult(api('/tasks/run', { index: task.index }));
        if (result && result.id) selectChat(result.id);
      } }, 'Run now'),
      h('button', { class: 'btn small danger', onclick: async () => {
        if (await confirmDialog(`Delete the scheduled task ${task.name}?`, 'Delete', true)) settingsResult(api('/tasks/delete', { index: task.index }));
      } }, 'Delete'))) : h('div', { class: 'muted' }, 'No scheduled tasks.'),
    h('div', { class: 'form-box' },
      h('label', { class: 'field' }, 'Name'), name,
      h('label', { class: 'field' }, 'Schedule'), h('div', { class: 'inline-field' }, schedule, presets),
      h('div', { class: 'hint' }, 'Cron: minute hour day month weekday, or @hourly, @daily, @weekly.'),
      h('label', { class: 'field' }, 'Folder'),
      h('div', { class: 'inline-field' }, folder, h('button', { class: 'btn', onclick: async () => { const p = await pickPath({ start: folder.value || prefs().default_cwd, title: 'Folder for the task' }); if (p) folder.value = p; } }, 'Browse…')),
      h('label', { class: 'field' }, 'Prompt'), prompt,
      h('div', { class: 'form-actions' }, h('button', { class: 'btn primary', onclick: () => settingsResult(api('/tasks/add', { name: name.value, schedule: schedule.value, folder: folder.value, prompt: prompt.value })) }, 'Schedule'))));
}

function keySettings() {
  const rows = [
    ['Enter', 'Send'], ['Shift+Enter', 'New line'], ['↑ (empty message box)', 'Edit your last message'],
    ['Esc', 'Cancel an edit, a rename or a dialog'], ['Ctrl+B', 'Hide or show the sidebar'],
    ['Alt+N', 'New chat'], ['Alt+Shift+N', 'New incognito chat'], ['Ctrl+K', 'Search chats'],
    ['Ctrl+,', 'Settings'], ['Ctrl+Shift+Backspace', 'Stop the reply'],
  ];
  return h('div', {},
    h('table', { class: 'keys' }, rows.map(([keys, what]) => h('tr', {}, h('td', {}, h('kbd', {}, keys)), h('td', {}, what)))),
    h('p', { class: 'muted' }, 'Paste or drop files on the message box to attach them. Click an image or diagram to enlarge it.'));
}

// ----- page-wide handlers ------------------------------------------------

document.addEventListener('click', (e) => {
  const target = e.target;
  if (!(target instanceof Element)) return;
  const copyButton = target.closest('.copy-code');
  if (copyButton) {
    const code = copyButton.closest('.codeblock')?.querySelector('pre');
    if (code) copy(code.innerText);
    return;
  }
  const img = target.closest('.md img');
  if (img) {
    lightbox(img.getAttribute('src'), img.getAttribute('alt'), !!img.closest('.diagram'));
    return;
  }
  const link = target.closest('.md a[href]');
  if (link) {
    const href = link.getAttribute('href');
    if (href && !href.startsWith('#')) {
      e.preventDefault();
      window.open(href, '_blank', 'noopener');
    }
  }
});

document.addEventListener('keydown', (e) => {
  const ctrl = e.ctrlKey || e.metaKey;
  if (ctrl && !e.shiftKey && e.key.toLowerCase() === 'b') { e.preventDefault(); toggleSidebar(); }
  else if (e.altKey && e.key.toLowerCase() === 'n') { e.preventDefault(); newChat(e.shiftKey ? { incognito: true } : {}); }
  else if (ctrl && e.key === ',') { e.preventDefault(); openSettings(); }
  else if (ctrl && e.key.toLowerCase() === 'k') {
    e.preventDefault();
    if (prefs().sidebar_hidden) setPref('sidebar_hidden', false).then(() => $('#search')?.focus());
    else $('#search')?.focus();
  } else if (ctrl && e.shiftKey && e.key === 'Backspace') {
    const c = chat();
    if (c && c.meta.busy) { e.preventDefault(); attempt(api(`/chat/${c.meta.id}/stop`, {})); }
  } else if (e.key === 'Escape') {
    if (S.renamingSession) { S.renamingSession = null; renderSidebarList(); }
    else if (S.screen !== 'chat') { S.screen = 'chat'; render(); }
  }
});

$('#scrim').addEventListener('click', () => setPref('sidebar_hidden', true));
window.addEventListener('beforeunload', saveDraft);
window.addEventListener('resize', () => autosize($('#composer')));

// ----- start ------------------------------------------------------------

(async function start() {
  await loadState();
  if (!S.state) return;
  const match = location.hash.match(/chat=(\d+)/);
  const wanted = match ? Number(match[1]) : null;
  if (wanted !== null && S.state.chats.some((meta) => meta.id === wanted)) {
    await selectChat(wanted);
  } else {
    await newChat();
  }
  connect();
})();
