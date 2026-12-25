'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const Module = require('node:module');
const os = require('node:os');
const path = require('node:path');
const { test, after } = require('node:test');

const root = path.join(__dirname, '..');
const manifest = require('../package.json');
const folder = fs.mkdtempSync(path.join(os.tmpdir(), 'ene-vscode-'));
const file = path.join(folder, 'a.txt');
fs.writeFileSync(file, 'old\n');

const command = path.join(folder, 'ene');
fs.writeFileSync(command, `#!/bin/sh\nexec "${process.execPath}" "${path.join(__dirname, 'fake-ene.js')}" "$@"\n`, { mode: 0o755 });

/** The parts of the vscode module the extension uses. */
const uri = (fsPath, scheme = 'file') => ({ scheme, fsPath, path: fsPath, toString: () => `${scheme}://${fsPath}` });
const registered = new Map();
const executed = [];
const state = new Map();
class EventEmitter {
  event = () => ({ dispose() {} });
  fire() {}
  dispose() {}
}
const disposable = () => ({ dispose() {} });
const vscode = {
  EventEmitter,
  CodeAction: class { constructor(title) { this.title = title; } },
  CodeActionKind: { QuickFix: 'quickfix' },
  Uri: { file: uri, joinPath: (base, ...rest) => uri(path.join(base.fsPath, ...rest)), from: ({ scheme, path: p }) => uri(p, scheme) },
  commands: {
    registerCommand: (name, run) => (registered.set(name, run), disposable()),
    executeCommand: async (...args) => void executed.push(args),
  },
  Position: class { constructor(line, character) { Object.assign(this, { line, character }); } },
  Range: class { constructor(start, end) { Object.assign(this, { start, end }); } },
  languages: { registerCodeActionsProvider: disposable },
  window: {
    activeTextEditor: {
      document: { uri: uri(file), getText: () => 'old' },
      selection: { isEmpty: false, start: { line: 0, character: 0 }, end: { line: 1, character: 0 } },
    },
    visibleTextEditors: [],
    createOutputChannel: () => ({ append() {}, appendLine() {}, show() {}, dispose() {} }),
    registerWebviewViewProvider: (_id, provider) => ((vscode.provider = provider), disposable()),
    activeColorTheme: { kind: 1 },
    onDidChangeActiveColorTheme: disposable,
    showErrorMessage: (text) => assert.fail(text),
    onDidChangeActiveTextEditor: disposable,
    onDidChangeTextEditorSelection: disposable,
  },
  workspace: {
    workspaceFolders: [{ uri: uri(folder) }],
    textDocuments: [],
    asRelativePath: (value) => path.relative(folder, value.fsPath ?? value),
    getConfiguration: () => ({ get: (key, fallback) => (key === 'command' ? command : fallback) }),
    getWorkspaceFolder: () => ({ uri: uri(folder) }),
    registerTextDocumentContentProvider: disposable,
    fs: {
      readFile: async (target) => fs.readFileSync(target.fsPath),
      writeFile: async (target, data) => fs.writeFileSync(target.fsPath, data),
    },
  },
};
const load = Module._load;
Module._load = (name, ...rest) => (name === 'vscode' ? vscode : load(name, ...rest));
const extension = require('../extension.js');

extension.activate({
  extensionUri: uri(root),
  extension: { packageJSON: manifest },
  subscriptions: [],
  workspaceState: { get: (key, fallback) => state.get(key) ?? fallback, update: (key, value) => void state.set(key, value) },
});
const posted = [];
let receive;
const webview = { asWebviewUri: (value) => value, onDidReceiveMessage: (run) => (receive = run), postMessage: (m) => posted.push(m) };
vscode.provider.resolveWebviewView({ visible: true, onDidDispose: disposable, webview });
after(() => {
  extension.deactivate();
  fs.rmSync(folder, { recursive: true });
});

async function eventually(check) {
  for (let i = 0; i < 500; i++) {
    const found = check();
    if (found) return found;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(`nothing matched; saw ${JSON.stringify(posted)}`);
}
/** The first posted message `wanted` accepts, dropping what came before it. */
const until = (wanted) => eventually(() => {
  const index = posted.findIndex(wanted);
  return index >= 0 && posted.splice(0, index + 1).at(-1);
});
let nextId = 1;
/** A request of the page, answered through the extension. */
async function request(target, body, more = {}) {
  const id = nextId++;
  const headers = body ? { 'X-Ene': '1' } : {};
  receive({ t: 'fetch', id, path: target, method: body ? 'POST' : 'GET', headers, body: body && JSON.stringify(body), ...more });
  const { status, bytes } = await until((m) => m.t === 'response' && m.id === id);
  return { status, ...JSON.parse(Buffer.from(bytes).toString()) };
}
/** Waits for the page showing `chat` and starts it as its scripts do. */
async function open(chat) {
  await eventually(() => webview.html?.includes(`chat=${chat}'`));
  receive({ t: 'ready' });
  receive({ t: 'current', id: chat });
  receive({ t: 'events' });
  await until((m) => m.t === 'event' && m.data.includes('hello'));
}

test('every contributed command is registered', () => {
  for (const { command: name } of manifest.contributes.commands) assert.ok(registered.has(name), name);
});

test('the panel is the web app, with the bridge before its script', async () => {
  await open(1);
  const { html } = webview;
  assert.match(html, /<body class="light"><main id="main">app/);
  assert.ok(html.indexOf('acquireVsCodeApi') < html.indexOf('/* /app.js */'));
  assert.ok(html.includes('"<\\/script>"'), 'a script cannot end its element');
});

test('the state has the panel\'s own theme and sidebar, and chats this folder', async () => {
  const state = await request('/api/state');
  assert.deepEqual(state.prefs, { sidebar_hidden: true, light_theme: true });
  assert.equal(state.chats[0].cwd, folder);
  assert.equal((await request('/api/prefs', { sidebar_hidden: false })).got, undefined, 'kept from the server');
  assert.equal((await request('/api/state')).prefs.sidebar_hidden, false);
  assert.equal((await request('/api/prefs', { text_size: 14 })).got, '{"text_size":14}');
});

test('only the server\'s API is relayed', async () => {
  assert.equal((await request('http://example.com/')).status, 502);
});

test('a message takes the selection along, and the change is listed', async () => {
  const { got } = await request('/api/chat/1/send', { text: 'hi', edit: null }, { withContext: true });
  assert.equal(JSON.parse(got).text, `hi\n\n[file: ${file}:1]\n\`\`\`\nold\n\`\`\``);
  const command = await request('/api/chat/1/send', { text: '/cost', edit: null }, { withContext: true });
  assert.equal(JSON.parse(command.got).text, '/cost');
  receive({ t: 'ready' });
  const { files } = await until((m) => m.t === 'changes');
  assert.deepEqual(files, [{ file, label: 'a.txt', created: false }], 'not those of other windows');
});

test('a change can be shown and reverted', async () => {
  await registered.get('ene.reviewChanges')();
  const [, original, now] = executed.find(([name]) => name === 'vscode.diff');
  assert.equal(vscode.provider.provideTextDocumentContent(original), 'old\n');
  assert.equal(now.fsPath, file);
  posted.length = 0;
  await registered.get('ene.revertChange')(uri(file));
  assert.equal(fs.readFileSync(file, 'utf8'), 'old\n');
  assert.deepEqual((await until((m) => m.t === 'changes')).files, []);
});

test('a link to a file opens it at its line', async () => {
  receive({ t: 'open', href: `/api/file?path=${encodeURIComponent(`${file}:12`)}` });
  const [, target, { selection }] = await eventually(() => executed.find(([name]) => name === 'vscode.open'));
  assert.equal(target.fsPath, file);
  assert.equal(selection.start.line, 11);
});

test('when the server ends, it is started again with the same conversation', async () => {
  receive({ t: 'fetch', id: 0, path: '/api/chat/1/send', method: 'POST', headers: { 'X-Ene': '1' }, body: '{"text":"crash"}' });
  await until((m) => m.t === 'disconnected');
  await open(7);
});
