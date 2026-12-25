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
  languages: { registerCodeActionsProvider: disposable },
  window: {
    activeTextEditor: {
      document: { uri: uri(file), getText: () => 'old' },
      selection: { isEmpty: false, start: { line: 0, character: 0 }, end: { line: 1, character: 0 } },
    },
    visibleTextEditors: [],
    createOutputChannel: () => ({ append() {}, appendLine() {}, show() {}, dispose() {} }),
    registerWebviewViewProvider: (_id, provider) => ((vscode.provider = provider), disposable()),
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
vscode.provider.resolveWebviewView({
  visible: true,
  onDidDispose: disposable,
  webview: { asWebviewUri: (value) => value, cspSource: 'x', onDidReceiveMessage: (run) => (receive = run), postMessage: (m) => posted.push(m) },
});
after(() => {
  extension.deactivate();
  fs.rmSync(folder, { recursive: true });
});

/** The first posted message `wanted` accepts, dropping what came before it. */
async function until(wanted) {
  for (let i = 0; i < 500; i++) {
    const index = posted.findIndex(wanted);
    if (index >= 0) return posted.splice(0, index + 1).at(-1);
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(`nothing matched; saw ${JSON.stringify(posted)}`);
}
const idle = (m) => m.t === 'state' && !m.running && !m.starting;

test('every contributed command is registered', () => {
  for (const { command: name } of manifest.contributes.commands) assert.ok(registered.has(name), name);
});

test('a turn sends the selection, asks, and lists the change', async () => {
  receive({ t: 'ready' });
  receive({ t: 'send', text: 'hi', withContext: true });
  const { text } = await until((m) => m.t === 'text');
  assert.deepEqual(JSON.parse(text), [
    { type: 'text', text: 'hi' },
    { type: 'resource', resource: { uri: `file://${file}:1`, text: 'old' } },
  ]);
  const asked = await until((m) => m.t === 'permission');
  receive({ t: 'permission', id: asked.id, optionId: 'allow', name: 'Allow once' });
  assert.equal((await until((m) => m.t === 'toolDone')).file, file);
  const { changes } = await until(idle);
  assert.deepEqual(changes, [{ file, label: 'a.txt', created: false }]);
  assert.equal(fs.readFileSync(file, 'utf8'), 'new\n');
});

test('a change can be shown and reverted', async () => {
  await registered.get('ene.reviewChanges')();
  const [, original, now] = executed.find(([name]) => name === 'vscode.diff');
  assert.equal(vscode.provider.provideTextDocumentContent(original), 'old\n');
  assert.equal(now.fsPath, file);
  await registered.get('ene.revertChange')(uri(file));
  assert.equal(fs.readFileSync(file, 'utf8'), 'old\n');
  assert.deepEqual((await until((m) => m.t === 'state')).changes, []);
});

test('stop ends the turn and drops queued messages', async () => {
  receive({ t: 'send', text: 'wait' });
  await until((m) => m.t === 'state' && m.running);
  receive({ t: 'send', text: 'never sent' });
  await until((m) => m.t === 'state' && m.queued === 1);
  receive({ t: 'stop' });
  assert.equal((await until((m) => m.t === 'end')).cancelled, true);
  await until(idle);
});

test('a crash is reported, and the next message resumes the session', async () => {
  receive({ t: 'send', text: 'crash' });
  assert.match((await until((m) => m.t === 'error')).text, /ene exited \(code 3\)/);
  await until(idle);
  receive({ t: 'send', text: 'again' });
  const asked = await until((m) => m.t === 'permission');
  assert.ok(!posted.some((m) => m.t === 'user' && m.text === 'earlier'), 'the replay is not shown twice');
  receive({ t: 'permission', id: asked.id, optionId: 'deny', name: 'Deny' });
  await until(idle);
});

test('an earlier chat is replayed', async () => {
  vscode.window.showQuickPick = async ([first]) => first;
  await registered.get('ene.history')();
  assert.equal((await until((m) => m.t === 'user')).text, 'earlier');
  await until(idle);
});
