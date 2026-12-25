'use strict';
(() => {
  const vscode = acquireVsCodeApi();
  const $ = (id) => document.getElementById(id);
  const log = $('log');
  const input = $('input');
  let images = [];
  let withContext = true;
  let context = '';
  let running = false;
  /** The reply or thinking being streamed: { kind, text, body }. */
  let stream;
  const tools = new Map();
  const permissions = new Map();

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function button(label, onClick, className) {
    const node = el('button', className, label);
    node.type = 'button';
    node.addEventListener('click', onClick);
    return node;
  }

  // ---- Markdown, built as DOM nodes: nothing from the model is parsed as HTML

  const INLINE = /(`+)([^]*?[^`])\1(?!`)|\*\*([^]+?)\*\*|\*([^\s*][^*]*?)\*|\[([^\]]+)\]\(([^)\s]+)\)|(https?:\/\/[^\s<>)\]]+)/g;

  function link(label, target) {
    const node = el('a', '', label);
    node.href = '#';
    node.title = target;
    node.addEventListener('click', (event) => {
      event.preventDefault();
      if (/^https?:/i.test(target)) vscode.postMessage({ t: 'openLink', href: target });
      else {
        const [, file, line] = /^(?:file:\/\/)?(.*?)(?:(?::|#L)(\d+).*)?$/.exec(target);
        vscode.postMessage({ t: 'openFile', path: file, line: line && Number(line) });
      }
    });
    return node;
  }

  function inline(parent, text) {
    let end = 0;
    for (const match of text.matchAll(INLINE)) {
      parent.append(text.slice(end, match.index));
      end = match.index + match[0].length;
      const [, , code, bold, italic, label, target, url] = match;
      if (code !== undefined) {
        const file = /^[\w./-]+\.\w+(:\d+)?$/.test(code) && (code.includes('/') || code.includes(':'));
        const node = el('code');
        node.append(file ? link(code, code) : code);
        parent.append(node);
      } else if (bold !== undefined) inline(parent.appendChild(el('strong')), bold);
      else if (italic !== undefined) inline(parent.appendChild(el('em')), italic);
      else if (label !== undefined) parent.append(link(label, target));
      else parent.append(link(url, url));
    }
    parent.append(text.slice(end));
  }

  function codeBlock(text) {
    const box = el('div', 'code');
    box.append(button('Copy', () => vscode.postMessage({ t: 'copy', text }), 'copy'), el('pre', '', text));
    return box;
  }

  const cells = (line) => line.trim().replace(/^\||\|$/g, '').split('|').map((cell) => cell.trim());

  function markdown(text) {
    const out = document.createDocumentFragment();
    const lines = text.split('\n');
    let paragraph = [];
    const flush = () => {
      if (paragraph.length > 0) inline(out.appendChild(el('p')), paragraph.join('\n'));
      paragraph = [];
    };
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      let match;
      if ((match = /^\s*(`{3,}|~{3,})/.exec(line))) {
        flush();
        const code = [];
        while (++i < lines.length && !lines[i].trim().startsWith(match[1])) code.push(lines[i]);
        out.append(codeBlock(code.join('\n')));
      } else if ((match = /^(#{1,6})\s+(.*)/.exec(line))) {
        flush();
        inline(out.appendChild(el(`h${Math.min(6, match[1].length + 1)}`)), match[2]);
      } else if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
        flush();
        out.append(el('hr'));
      } else if (line.includes('|') && /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/.test(lines[i + 1] ?? '')) {
        flush();
        const table = el('table');
        const row = (tag, source) => {
          const tr = table.appendChild(el('tr'));
          for (const cell of cells(source)) inline(tr.appendChild(el(tag)), cell);
        };
        row('th', line);
        for (i += 2; i < lines.length && lines[i].includes('|'); i++) row('td', lines[i]);
        i--;
        out.append(table);
      } else if ((match = /^(\s*)([-*+]|\d+[.)])\s+(.*)/.exec(line))) {
        flush();
        const item = el('div', 'item');
        item.style.setProperty('--depth', String(Math.min(6, Math.floor(match[1].length / 2))));
        item.append(el('span', 'marker', /\d/.test(match[2]) ? match[2] : '•'));
        inline(item.appendChild(el('span')), match[3]);
        out.append(item);
      } else if ((match = /^>\s?(.*)/.exec(line))) {
        flush();
        inline(out.appendChild(el('blockquote')), match[1]);
      } else if (line.trim() === '') flush();
      else paragraph.push(line);
    }
    flush();
    return out;
  }

  // ---- the conversation

  function add(node) {
    log.append(node);
    return node;
  }

  let drawing = false;
  function draw() {
    if (drawing) return;
    drawing = true;
    requestAnimationFrame(() => {
      drawing = false;
      if (stream) paint(stream);
    });
  }

  /** Runs `change` and keeps the view at the end if it was there. */
  function pinned(change) {
    const atEnd = log.scrollHeight - log.scrollTop - log.clientHeight < 40;
    change();
    if (atEnd) log.scrollTop = log.scrollHeight;
  }

  function paint(target) {
    pinned(() => target.body.replaceChildren(markdown(target.text)));
  }

  function endStream() {
    if (stream) paint(stream);
    stream = undefined;
  }

  function streamed(kind, text) {
    if (stream?.kind !== kind) {
      if (!text.trim()) return;
      endStream();
      let body;
      if (kind === 'thought') {
        const box = add(el('details', 'thought'));
        box.append(el('summary', '', 'Thinking'));
        body = box.appendChild(el('div'));
      } else body = add(el('div', 'reply'));
      stream = { kind, text: '', body };
    }
    stream.text += text;
    draw();
  }

  function show(event) {
    if (event.t === 'text' || event.t === 'thought') {
      streamed(event.t, event.text);
      return;
    }
    endStream();
    switch (event.t) {
      case 'user': {
        const box = add(el('div', 'user', event.text));
        const extra = [event.context, event.images ? `${event.images} image(s)` : ''].filter(Boolean).join(' · ');
        if (extra) box.append(el('div', 'extra', extra));
        log.scrollTop = log.scrollHeight;
        break;
      }
      case 'tool': {
        const box = add(el('details', `tool ${event.status}`));
        const summary = box.appendChild(el('summary', '', event.title));
        if (event.path) {
          summary.append(' ', button('open', (click) => {
            click.preventDefault();
            vscode.postMessage({ t: 'openFile', path: event.path });
          }, 'link'));
        }
        if (event.input) box.append(el('pre', 'input', event.input));
        tools.set(event.id, box);
        break;
      }
      case 'toolDone': {
        const box = tools.get(event.id);
        if (!box) break;
        box.className = `tool ${event.status}`;
        if (event.output) box.append(el('pre', '', event.output));
        if (event.file) {
          box.querySelector('summary').append(' ', button('diff', (click) => {
            click.preventDefault();
            vscode.postMessage({ t: 'diff', file: event.file });
          }, 'link'));
        }
        break;
      }
      case 'permission': {
        const box = add(el('div', 'permission'));
        box.append(el('div', 'title', `Allow ${event.title}?`), el('pre', '', event.detail));
        const row = box.appendChild(el('div', 'row'));
        for (const { optionId, name, kind } of event.options) {
          const answer = () => vscode.postMessage({ t: 'permission', id: event.id, optionId, name });
          row.append(button(name, answer, kind === 'reject_once' ? 'secondary' : ''));
        }
        permissions.set(event.id, row);
        break;
      }
      case 'answered':
        permissions.get(event.id)?.replaceWith(el('div', 'extra', event.name));
        permissions.delete(event.id);
        break;
      case 'end':
        for (const row of permissions.values()) row.replaceWith(el('div', 'extra', 'Not answered'));
        permissions.clear();
        if (event.cancelled) add(el('div', 'extra', 'Stopped'));
        break;
      case 'error':
        add(el('div', 'error', event.text));
        break;
    }
  }

  function reset(events) {
    stream = undefined;
    tools.clear();
    permissions.clear();
    log.replaceChildren();
    for (const event of events) show(event);
    endStream();
    log.scrollTop = log.scrollHeight;
  }

  function showState(state) {
    running = state.running;
    $('stop').hidden = !(state.running || state.starting);
    $('send').textContent = running ? 'Queue' : 'Send';
    const status = $('status');
    const queued = state.queued ? ` · ${state.queued} queued` : '';
    status.textContent = (state.starting ? 'Starting ene…' : running ? 'Working…' : '') + (running ? queued : '');
    status.hidden = !status.textContent;
    const box = $('changes');
    box.hidden = state.changes.length === 0;
    box.replaceChildren(el('div', 'title', `Changed files (${state.changes.length})`));
    for (const { file, label, created } of state.changes) {
      const row = box.appendChild(el('div', 'row'));
      const act = (t) => () => vscode.postMessage({ t, file });
      const name = button(created ? `${label} (new)` : label, act('diff'), 'link name');
      name.title = 'Show what ene changed';
      row.append(name, button('Keep', act('keep'), 'secondary'), button('Revert', act('revert'), 'secondary'));
    }
  }

  // ---- the input

  function save() {
    vscode.setState({ draft: input.value });
  }

  function showContext() {
    const chip = $('context');
    chip.hidden = !context;
    chip.textContent = context;
    chip.classList.toggle('off', !withContext);
    chip.setAttribute('aria-pressed', String(withContext));
  }

  function showImages() {
    $('images').replaceChildren(...images.map((image, index) => button(`image ${index + 1} ✕`, () => {
      images.splice(index, 1);
      showImages();
    }, 'secondary')));
  }

  function send() {
    const text = input.value;
    if (!text.trim() && images.length === 0) return;
    vscode.postMessage({ t: 'send', text, images, withContext });
    input.value = '';
    images = [];
    showImages();
    save();
  }

  function insert(text) {
    const { selectionStart: start, selectionEnd: end, value } = input;
    const space = start > 0 && !/\s/.test(value[start - 1]) ? ' ' : '';
    input.setRangeText(space + text, start, end, 'end');
    input.focus();
    save();
  }

  input.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      send();
    } else if (event.key === 'Escape' && running) vscode.postMessage({ t: 'stop' });
  });
  input.addEventListener('input', save);
  input.addEventListener('paste', (event) => {
    for (const item of event.clipboardData?.items ?? []) {
      if (!/^image\/(png|jpeg|gif|webp)$/.test(item.type)) continue;
      event.preventDefault();
      const reader = new FileReader();
      reader.addEventListener('load', () => {
        images.push({ mimeType: item.type, data: String(reader.result).split(',')[1] });
        showImages();
      });
      reader.readAsDataURL(item.getAsFile());
    }
  });
  $('send').addEventListener('click', send);
  $('stop').addEventListener('click', () => vscode.postMessage({ t: 'stop' }));
  $('attach').addEventListener('click', () => vscode.postMessage({ t: 'attach' }));
  $('context').addEventListener('click', () => {
    withContext = !withContext;
    showContext();
  });

  window.addEventListener('message', ({ data }) => {
    switch (data.t) {
      case 'reset':
        reset(data.events);
        break;
      case 'state':
        showState(data);
        break;
      case 'context':
        context = data.label;
        showContext();
        break;
      case 'insert':
        insert(data.text);
        break;
      case 'focus':
        input.focus();
        break;
      default:
        pinned(() => show(data));
    }
  });
  input.value = vscode.getState()?.draft ?? '';
  vscode.postMessage({ t: 'ready' });
})();
