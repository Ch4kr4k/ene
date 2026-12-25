'use strict';
const vscode = require('vscode');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const { Server } = require('./server');

const ORIGINAL = 'ene-original';
const MAX_SELECTION = 50_000;

let log;
let chat;

/** The ene program to run. */
function eneCommand() {
  const configured = vscode.workspace.getConfiguration('ene').get('command', '').trim();
  if (configured) return configured.replace(/^~(?=\/)/, os.homedir());
  const local = path.join(os.homedir(), '.local/bin/ene');
  return fs.existsSync(local) ? local : 'ene';
}

function eneEnv() {
  return { ...process.env, ...vscode.workspace.getConfiguration('ene').get('env', {}) };
}

/** The folder ene works in: the active file's, else the first one open. */
function workspaceFolder() {
  const active = vscode.window.activeTextEditor?.document.uri;
  const folder = active && vscode.workspace.getWorkspaceFolder(active);
  return (folder ?? vscode.workspace.workspaceFolders?.[0])?.uri.fsPath;
}

/** The open file and selection, as the chat shows and sends them. */
function editorContext(editor) {
  if (!editor || editor.document.uri.scheme !== 'file') return undefined;
  const { document, selection } = editor;
  const file = document.uri.fsPath;
  const name = vscode.workspace.asRelativePath(document.uri, false);
  if (selection.isEmpty) return { file, label: name };
  const first = selection.start.line + 1;
  // A selection that ends at the start of a line does not include it.
  const last = Math.max(first, selection.end.line + (selection.end.character === 0 ? 0 : 1));
  const range = first === last ? `${first}` : `${first}-${last}`;
  return { file, range, label: `${name}:${range}`, text: document.getText(selection).slice(0, MAX_SELECTION) };
}

/** What `path` of a link to a local file names: the file, and a line in it. */
function linkedFile(target) {
  if (fs.existsSync(target)) return { file: target };
  const [, file, line] = /^(.*?)(?:(?::|#L)(\d+)\D?.*)?$/.exec(target);
  return { file, line: line && Number(line) };
}

/** A page with only `text`, and what to do about it when it is an error. */
function message(text, failed = false) {
  const nonce = crypto.randomBytes(16).toString('hex');
  const shown = text.replace(/[&<>]/g, (char) => `&#${char.charCodeAt(0)};`);
  const actions = `<button data-t="reload">Try again</button> <button data-t="showLog">Show log</button>
<script nonce="${nonce}">const vscode = acquireVsCodeApi();
for (const button of document.querySelectorAll('button')) button.onclick = () => vscode.postMessage({ t: button.dataset.t });</script>`;
  return `<!DOCTYPE html><html lang="en"><head><meta charset="UTF-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'nonce-${nonce}'"></head>
<body><pre>${shown}</pre>${failed ? actions : ''}</body></html>`;
}

class Chat {
  constructor(context) {
    this.context = context;
    this.view = undefined;
    /** Promise of the running `ene --web`, once the panel needed it. */
    this.server = undefined;
    this.closeEvents = undefined;
    /** The chat on screen, and its session file for after a restart. */
    this.current = undefined;
    this.session = undefined;
    /** Chats shown in this window: the server may have other windows' too. */
    this.shown = new Set();
    /** Changed files: path -> { original: text or null (created), latest }. */
    this.changes = new Map();
    this.originals = new vscode.EventEmitter();
    this.editorContext = undefined;
    /** Messages for the page until it can take them. */
    this.ready = false;
    this.outbox = [];
    this.disposed = false;
  }

  // ---- the view

  async resolveWebviewView(view) {
    this.view = view;
    const media = vscode.Uri.joinPath(this.context.extensionUri, 'media');
    view.webview.options = { enableScripts: true, localResourceRoots: [media] };
    view.webview.onDidReceiveMessage((message) => this.onMessage(message).catch((error) => this.fail(error)));
    view.onDidDispose(() => {
      if (this.view !== view) return;
      this.view = undefined;
      this.ready = false;
      this.closeEvents?.();
    });
    await this.load();
  }

  /** Shows the web app, starting its server if there is none. */
  async load() {
    const view = this.view;
    if (!view) return;
    this.ready = false;
    this.closeEvents?.();
    view.webview.html = message('Starting ene…');
    try {
      const server = await this.ensureServer();
      const id = await this.chatToShow(server);
      const html = await this.page(server, view.webview, id);
      if (this.view === view) view.webview.html = html;
    } catch (error) {
      log.appendLine(`error: ${error.stack ?? error}`);
      if (this.view === view) view.webview.html = message(error.message, true);
    }
  }

  ensureServer() {
    if (!this.server) {
      const command = eneCommand();
      log.appendLine(`starting ${command} --web`);
      const starting = Server.start({ command, env: eneEnv(), cwd: workspaceFolder() ?? os.homedir(), log: (text) => log.append(text) });
      this.server = starting;
      starting.catch(() => {
        if (this.server === starting) this.server = undefined;
      });
    }
    return this.server;
  }

  /** The chat the page opens with: the one shown before, else a new one. */
  async chatToShow(server) {
    const { chats } = JSON.parse(await server.text('/api/state'));
    if (this.current !== undefined && chats.some(({ id }) => id === this.current)) return this.current;
    if (this.session) {
      // The server was restarted: open the conversation again.
      const opened = await server.post('/api/chat/open', { path: this.session }).catch(() => undefined);
      if (opened) return opened.id;
    }
    return (await server.post('/api/chat/new', { cwd: workspaceFolder() })).id;
  }

  /** The web app's page, with its files inline and the bridge before them. */
  async page(server, webview, chat) {
    const paths = ['/', '/app.css', '/hl.css', '/app.js'];
    const [index, css, highlight, script] = await Promise.all(paths.map((name) => server.text(name)));
    const body = /<body[^>]*>([^]*)<\/body>/.exec(index)?.[1];
    if (!body) throw new Error('This ene serves a page the extension does not know. Update both.');
    const own = (name) => fs.readFileSync(path.join(__dirname, 'media', name), 'utf8');
    const inline = (code) => code.replace(/<\/(script|style)/gi, '<\\/$1');
    const nonce = crypto.randomBytes(16).toString('hex');
    const csp = [
      "default-src 'none'", `script-src 'nonce-${nonce}'`, "style-src 'unsafe-inline'",
      'img-src data: blob: http: https:', 'media-src blob:', 'font-src data:',
    ].join('; ');
    return `<!DOCTYPE html>
<html lang="en"><head><meta charset="UTF-8">
<meta http-equiv="Content-Security-Policy" content="${csp}">
<meta name="viewport" content="width=device-width, initial-scale=1"><title>ene</title>
<style>${inline(css)}</style><style>${inline(highlight)}</style><style>${own('panel.css')}</style></head>
<body class="${this.lightTheme() ? 'light' : 'dark'}">${body}
<script nonce="${nonce}">location.hash = 'chat=${chat}';</script>
<script nonce="${nonce}">${inline(own('bridge.js'))}</script>
<script nonce="${nonce}">${inline(script)}</script>
</body></html>`;
  }

  lightTheme() {
    // ColorThemeKind: Light is 1, HighContrastLight 4.
    return [1, 4].includes(vscode.window.activeColorTheme.kind);
  }

  post(value) {
    if (this.ready) this.view?.webview.postMessage(value);
    else this.outbox.push(value);
  }

  fail(error) {
    log.appendLine(`error: ${error.stack ?? error}`);
    vscode.window.showErrorMessage(`ene: ${error.message ?? error}`);
  }

  sendContext(editor) {
    this.editorContext = editorContext(editor);
    if (this.ready) this.post({ t: 'context', label: this.editorContext?.label ?? '' });
  }

  sendChanges() {
    if (!this.ready) return;
    this.post({
      t: 'changes',
      files: [...this.changes].map(([file, change]) => ({
        file,
        label: vscode.workspace.asRelativePath(file, false),
        created: change.original === null,
      })),
    });
  }

  async onMessage(request) {
    switch (request.t) {
      case 'ready': {
        this.ready = true;
        this.sendContext(vscode.window.activeTextEditor);
        this.sendChanges();
        for (const value of this.outbox.splice(0)) this.post(value);
        break;
      }
      case 'reload':
        await this.load();
        break;
      case 'showLog':
        log.show();
        break;
      case 'fetch':
        await this.relay(request);
        break;
      case 'events':
        await this.follow();
        break;
      case 'current':
        if (this.current !== request.id) this.session = undefined;
        this.current = request.id;
        this.shown.add(request.id);
        break;
      case 'open':
        await this.openLink(request.href);
        break;
      case 'attach':
        await this.pickFile();
        break;
      case 'diff':
        await this.diff(request.file);
        break;
      case 'keep':
        this.keep(request.file);
        break;
      case 'revert':
        await this.revert(request.file);
        break;
    }
  }

  // ---- the page's requests and events

  async relay({ id, path: target, method, headers, body, withContext }) {
    const reply = (status, statusText, type, bytes) => {
      this.post({ t: 'response', id, status, statusText, type, bytes: new Uint8Array(bytes) });
    };
    const answer = (value) => reply(200, 'OK', 'application/json', Buffer.from(JSON.stringify(value)));
    try {
      if (!/^\/(api\/|icon\.png$)/.test(target)) throw new Error(`unexpected request: ${target}`);
      let data = body instanceof ArrayBuffer ? Buffer.from(body) : body;
      if (target === '/api/prefs') {
        // The panel's own, so a browser showing the same server keeps its.
        const { sidebar_hidden: hidden, light_theme: _theme, ...rest } = JSON.parse(data);
        if (hidden !== undefined) await this.context.workspaceState.update('sidebarHidden', hidden);
        if (Object.keys(rest).length === 0) return answer({ ok: true });
        data = JSON.stringify(rest);
      } else if (target === '/api/chat/new') {
        data = JSON.stringify({ cwd: workspaceFolder(), ...JSON.parse(data) });
      } else if (withContext && /^\/api\/chat\/\d+\/send$/.test(target)) {
        data = this.withEditorContext(data);
      }
      const server = await this.ensureServer();
      const response = await server.request(method, target, headers, data);
      if (target === '/api/state' && response.status === 200) {
        const state = JSON.parse(response.body.toString('utf8'));
        state.prefs.sidebar_hidden = this.context.workspaceState.get('sidebarHidden', true);
        state.prefs.light_theme = this.lightTheme();
        this.session = state.chats.find((chat) => chat.id === this.current)?.session_path ?? this.session;
        return answer(state);
      }
      reply(response.status, response.statusText, response.headers['content-type'], response.body);
    } catch (error) {
      log.appendLine(`error: ${error.stack ?? error}`);
      reply(502, 'ene is not reachable', 'application/json', Buffer.from(JSON.stringify({ ok: false, error: error.message })));
    }
  }

  /** Adds the open file, or the selected text, to a message being sent. */
  withEditorContext(data) {
    const context = this.editorContext;
    const sent = JSON.parse(data);
    // Slash commands are ene's own; an edited message has its context.
    if (!context || sent.text.startsWith('/') || typeof sent.edit === 'number') return data;
    const name = `[file: ${context.file}${context.range ? `:${context.range}` : ''}]`;
    const text = context.text ? `${name}\n\`\`\`\n${context.text.trimEnd()}\n\`\`\`` : name;
    return JSON.stringify({ ...sent, text: `${sent.text}\n\n${text}` });
  }

  /** Passes the server's events to the page until the server ends. */
  async follow() {
    this.closeEvents?.();
    const serving = this.ensureServer();
    const server = await serving;
    this.closeEvents = server.events((data) => {
      const event = JSON.parse(data);
      if (event.t === 'change') {
        if (this.shown.has(event.id)) this.recordChange(event);
        return;
      }
      if (event.t === 'notify') this.notify(event);
      if (event.t === 'chat' && event.id === this.current) this.session = event.meta.session_path ?? this.session;
      this.post({ t: 'event', data });
    }, () => {
      if (this.disposed) return;
      // Stopped, or another window that ran it was closed: start again.
      log.appendLine('ene --web ended');
      this.post({ t: 'disconnected' });
      if (this.server === serving) this.server = undefined;
      this.current = undefined;
      this.shown.clear();
      setTimeout(() => {
        if (!this.disposed) this.load();
      }, 1000);
    });
  }

  notify({ id, title, body }) {
    if (this.view?.visible || !this.shown.has(id)) return;
    vscode.window.showInformationMessage(body ? `${title}: ${body}` : title, 'Open Chat').then((choice) => {
      if (choice) vscode.commands.executeCommand('ene.open');
    });
  }

  dispose() {
    this.disposed = true;
    this.closeEvents?.();
    this.server?.then((server) => server.stop(), () => {});
  }

  // ---- files

  async pickFile() {
    const files = await vscode.workspace.findFiles('**/*', '**/{node_modules,target,.git}/**', 5000);
    const names = files.map((file) => vscode.workspace.asRelativePath(file, false)).sort();
    const name = await vscode.window.showQuickPick(names, { placeHolder: 'File to mention' });
    if (name) this.insert(`${name} `);
  }

  insert(text) {
    this.post({ t: 'insert', text });
  }

  /** Opens a link of the page: a local file here, an address outside. */
  async openLink(href) {
    const url = new URL(href, 'http://ene');
    if (url.host === 'ene' && url.pathname === '/api/file') {
      const { file, line } = linkedFile(url.searchParams.get('path') ?? '');
      const at = new vscode.Position(Math.max(0, (line ?? 1) - 1), 0);
      // `vscode.open` shows pictures too.
      await vscode.commands.executeCommand('vscode.open', vscode.Uri.file(file), line ? { selection: new vscode.Range(at, at) } : undefined);
    } else if (['http:', 'https:', 'mailto:'].includes(url.protocol) && url.host !== 'ene') {
      await vscode.env.openExternal(vscode.Uri.parse(href));
    }
  }

  recordChange({ path: file, old: oldText, new: newText }) {
    const known = this.changes.get(file);
    this.changes.set(file, { original: known ? known.original : (oldText ?? null), latest: newText });
    this.changesUpdated();
  }

  changesUpdated() {
    vscode.commands.executeCommand('setContext', 'ene.changedFiles', [...this.changes.keys()]);
    this.sendChanges();
  }

  provideTextDocumentContent(uri) {
    return this.changes.get(uri.path)?.original ?? '';
  }

  async diff(file) {
    if (!this.changes.has(file)) return;
    const original = vscode.Uri.from({ scheme: ORIGINAL, path: file });
    this.originals.fire(original);
    const title = `${path.basename(file)} (before ene ↔ now)`;
    await vscode.commands.executeCommand('vscode.diff', original, vscode.Uri.file(file), title);
  }

  async review() {
    if (this.changes.size === 0) {
      vscode.window.showInformationMessage('ene has changed no files in this chat.');
      return;
    }
    const files = [...this.changes.keys()];
    const picked = files.length === 1
      ? { file: files[0] }
      : await vscode.window.showQuickPick(
        files.map((file) => ({ label: vscode.workspace.asRelativePath(file, false), file })),
        { placeHolder: 'Changed files' },
      );
    if (picked) await this.diff(picked.file);
  }

  keep(file) {
    if (this.changes.delete(file)) this.changesUpdated();
  }

  /** Puts back what the file was before ene's first change in this chat. */
  async revert(file) {
    const change = this.changes.get(file);
    if (!change) return;
    const uri = vscode.Uri.file(file);
    const open = vscode.workspace.textDocuments.find((document) => document.uri.fsPath === file);
    const now = open?.isDirty
      ? open.getText()
      : await vscode.workspace.fs.readFile(uri).then((data) => Buffer.from(data).toString('utf8'), () => undefined);
    const name = path.basename(file);
    const created = change.original === null;
    if (now !== change.latest || created) {
      const question = now !== change.latest
        ? `${name} was changed after ene's edit. Reverting discards those changes too.`
        : `ene created ${name}. Reverting moves it to the trash.`;
      if ((await vscode.window.showWarningMessage(question, { modal: true }, 'Revert')) !== 'Revert') return;
    }
    if (open?.isDirty) {
      await vscode.window.showTextDocument(open);
      await vscode.commands.executeCommand('workbench.action.files.revert');
    }
    if (!created) await vscode.workspace.fs.writeFile(uri, Buffer.from(change.original, 'utf8'));
    else if (now !== undefined) await vscode.workspace.fs.delete(uri, { useTrash: true });
    this.keep(file);
  }
}

/** "Fix with ene" on errors and warnings. */
const fixProvider = {
  provideCodeActions(document, _range, { diagnostics }) {
    if (diagnostics.length === 0) return [];
    const action = new vscode.CodeAction('Fix with ene', vscode.CodeActionKind.QuickFix);
    const problems = diagnostics.map(
      (item) => `${vscode.workspace.asRelativePath(document.uri, false)}:${item.range.start.line + 1}: ${item.message}`,
    );
    action.command = { command: 'ene.fix', title: 'Fix with ene', arguments: [problems.join('\n')] };
    action.diagnostics = diagnostics;
    return [action];
  },
};

function activate(context) {
  log = vscode.window.createOutputChannel('ene');
  chat = new Chat(context);
  // Commands from a diff's title bar get the file; from the palette, none.
  const target = (uri) => (uri ?? vscode.window.activeTextEditor?.document.uri)?.fsPath;
  const commands = {
    'ene.open': async () => {
      await vscode.commands.executeCommand('ene.chat.focus');
      chat.post({ t: 'focus' });
    },
    'ene.newChat': async () => {
      await vscode.commands.executeCommand('ene.open');
      chat.post({ t: 'newChat' });
    },
    'ene.history': async () => {
      await vscode.commands.executeCommand('ene.chat.focus');
      chat.post({ t: 'chats' });
    },
    'ene.settings': async () => {
      await vscode.commands.executeCommand('ene.chat.focus');
      chat.post({ t: 'settings' });
    },
    'ene.addToChat': async () => {
      const selected = editorContext(vscode.window.activeTextEditor);
      if (!selected) return;
      await vscode.commands.executeCommand('ene.open');
      chat.insert(`${selected.label} `);
    },
    'ene.reviewChanges': () => chat.review(),
    'ene.keepChange': (uri) => chat.keep(target(uri)),
    'ene.revertChange': (uri) => chat.revert(target(uri)),
    'ene.fix': async (problems) => {
      await vscode.commands.executeCommand('ene.open');
      chat.post({ t: 'send', text: `Fix these problems:\n${problems}` });
    },
    'ene.openTerminal': () => {
      vscode.window.createTerminal({
        name: 'ene',
        shellPath: eneCommand(),
        cwd: workspaceFolder(),
        env: vscode.workspace.getConfiguration('ene').get('env', {}),
      }).show();
    },
    'ene.showLog': () => log.show(),
  };
  context.subscriptions.push(
    log,
    chat,
    chat.originals,
    vscode.window.registerWebviewViewProvider('ene.chat', chat, { webviewOptions: { retainContextWhenHidden: true } }),
    vscode.workspace.registerTextDocumentContentProvider(ORIGINAL, {
      onDidChange: chat.originals.event,
      provideTextDocumentContent: (uri) => chat.provideTextDocumentContent(uri),
    }),
    vscode.languages.registerCodeActionsProvider({ scheme: 'file' }, fixProvider, {
      providedCodeActionKinds: [vscode.CodeActionKind.QuickFix],
    }),
    vscode.window.onDidChangeActiveTextEditor((editor) => {
      // Focusing the chat itself leaves no active editor: keep the last one.
      if (editor || vscode.window.visibleTextEditors.length === 0) chat.sendContext(editor);
    }),
    // The page asks for its state again, which says light or dark.
    vscode.window.onDidChangeActiveColorTheme(() => chat.ready && chat.post({ t: 'event', data: '{"t":"state"}' })),
    vscode.window.onDidChangeTextEditorSelection(({ textEditor }) => {
      if (textEditor === vscode.window.activeTextEditor) chat.sendContext(textEditor);
    }),
    ...Object.entries(commands).map(([name, run]) => vscode.commands.registerCommand(name, run)),
  );
}

function deactivate() {
  chat?.dispose();
}

module.exports = { activate, deactivate };
