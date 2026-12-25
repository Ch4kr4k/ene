'use strict';
const vscode = require('vscode');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const { Agent } = require('./agent');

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

function eneArgs() {
  const config = vscode.workspace.getConfiguration('ene');
  const args = [];
  if (config.get('model')) args.push('--model', config.get('model'));
  if (config.get('permissionMode')) args.push('--permission-mode', config.get('permissionMode'));
  return args;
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

class Chat {
  constructor(context) {
    this.context = context;
    this.view = undefined;
    this.agent = undefined;
    this.opening = undefined;
    this.running = false;
    this.queue = [];
    /** What the view shows, sent again when it is created anew. */
    this.events = [];
    /** Changed files: path -> { original: text or null (created), latest }. */
    this.changes = new Map();
    this.originals = new vscode.EventEmitter();
    this.editorContext = undefined;
    /** Replaced by `clear`, so a turn of the old chat ends quietly. */
    this.generation = {};
  }

  // ---- the view

  resolveWebviewView(view) {
    this.view = view;
    const media = vscode.Uri.joinPath(this.context.extensionUri, 'media');
    view.webview.options = { enableScripts: true, localResourceRoots: [media] };
    view.webview.onDidReceiveMessage((message) => this.onMessage(message).catch((error) => this.fail(error)));
    view.onDidDispose(() => {
      if (this.view === view) this.view = undefined;
    });
    const nonce = crypto.randomBytes(16).toString('hex');
    const uri = (name) => view.webview.asWebviewUri(vscode.Uri.joinPath(media, name));
    view.webview.html = `<!DOCTYPE html>
<html lang="en"><head><meta charset="UTF-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${view.webview.cspSource}; script-src 'nonce-${nonce}';">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="${uri('chat.css')}"><title>ene</title></head>
<body>
<main id="log" aria-live="polite"></main>
<section id="changes" hidden></section>
<footer>
  <div id="status" hidden></div>
  <div id="images"></div>
  <textarea id="input" rows="3" placeholder="Ask ene… (Enter to send, Shift+Enter for a new line)" aria-label="Message"></textarea>
  <div id="bar">
    <button id="context" type="button" title="Send this file or selection with the message" hidden></button>
    <span class="grow"></span>
    <button id="attach" type="button" title="Mention a file">@</button>
    <button id="stop" type="button" hidden>Stop</button>
    <button id="send" type="button">Send</button>
  </div>
</footer>
<script nonce="${nonce}" src="${uri('chat.js')}"></script>
</body></html>`;
  }

  post(message) {
    this.view?.webview.postMessage(message);
  }

  /** Shows an event and keeps it for a view created later. */
  show(event) {
    const last = this.events.at(-1);
    if (last && last.t === event.t && (event.t === 'text' || event.t === 'thought')) last.text += event.text;
    else this.events.push({ ...event });
    this.post(event);
  }

  fail(error) {
    log.appendLine(`error: ${error.stack ?? error}`);
    this.show({ t: 'error', text: error.message ?? String(error) });
  }

  sendState() {
    this.post({
      t: 'state',
      running: this.running,
      starting: Boolean(this.opening),
      queued: this.queue.length,
      changes: [...this.changes].map(([file, change]) => ({
        file,
        label: vscode.workspace.asRelativePath(file, false),
        created: change.original === null,
      })),
    });
  }

  sendContext(editor) {
    this.editorContext = editorContext(editor);
    this.post({ t: 'context', label: this.editorContext?.label ?? '' });
  }

  async onMessage(message) {
    switch (message.t) {
      case 'ready':
        this.post({ t: 'reset', events: this.events });
        this.sendState();
        this.sendContext(vscode.window.activeTextEditor);
        break;
      case 'send':
        await this.send(message.text, { images: message.images, withContext: message.withContext });
        break;
      case 'stop':
        this.stop();
        break;
      case 'permission':
        if (this.agent?.answer(message.id, message.optionId)) {
          this.show({ t: 'answered', id: message.id, name: message.name });
        }
        break;
      case 'attach':
        await this.pickFile();
        break;
      case 'openFile':
        await this.openFile(message.path, message.line);
        break;
      case 'openLink': {
        const uri = vscode.Uri.parse(message.href);
        if (['http', 'https'].includes(uri.scheme)) await vscode.env.openExternal(uri);
        break;
      }
      case 'copy':
        await vscode.env.clipboard.writeText(message.text);
        break;
      case 'diff':
        await this.diff(message.file);
        break;
      case 'keep':
        this.keep(message.file);
        break;
      case 'revert':
        await this.revert(message.file);
        break;
    }
  }

  // ---- the agent

  async start(load) {
    const cwd = workspaceFolder();
    if (!cwd) throw new Error('Open a folder first: ene works in the folder that is open.');
    const command = eneCommand();
    const args = [...eneArgs(), 'acp', 'serve'];
    log.appendLine(`starting ${command} ${args.join(' ')} in ${cwd}`);
    const agent = new Agent({ command, args, cwd, env: eneEnv() });
    this.agent = agent;
    agent.on('log', (text) => log.append(text));
    agent.on('update', (update) => this.onUpdate(update));
    agent.on('permission', (request) => this.onPermission(request));
    agent.on('exit', (reason) => {
      log.appendLine(reason);
      if (this.agent !== agent) return;
      // The next message starts ene again, with this conversation.
      this.resume = agent.sessionId ?? this.resume;
      this.agent = undefined;
      if (!this.running && !this.opening) this.show({ t: 'error', text: reason });
    });
    const { version } = this.context.extension.packageJSON;
    try {
      await agent.open(cwd, load, { name: 'ene-vscode', version });
    } catch (error) {
      agent.dispose();
      if (this.agent === agent) this.agent = undefined;
      throw error;
    }
    return agent;
  }

  /** The running agent, started if there is none. */
  ensureAgent() {
    if (this.agent?.sessionId) return Promise.resolve(this.agent);
    if (!this.opening) {
      const resume = this.resume;
      this.resume = undefined;
      // The view already shows the conversation being resumed.
      this.replaying = resume !== undefined;
      this.track(this.start(resume).catch((error) => {
        this.resume ??= resume;
        throw error;
      }));
    }
    return this.opening;
  }

  /** Marks the chat as starting until `starting` settles. */
  track(starting) {
    const opening = starting.finally(() => {
      if (this.opening !== opening) return;
      this.opening = undefined;
      this.replaying = false;
      this.sendState();
    });
    this.opening = opening;
    this.sendState();
  }

  async send(text, { images = [], withContext = false } = {}) {
    if (!text.trim() && images.length === 0) return;
    const context = withContext ? this.editorContext : undefined;
    const blocks = [];
    if (text.trim()) blocks.push({ type: 'text', text });
    // Slash commands are ene's own and take no attachments.
    if (context && !text.startsWith('/')) {
      // ene reads the path as it is written, so it is not percent-encoded.
      const uri = `file://${context.file}${context.range ? `:${context.range}` : ''}`;
      blocks.push(
        context.text
          ? { type: 'resource', resource: { uri, text: context.text } }
          : { type: 'resource_link', uri, name: context.label },
      );
    }
    for (const image of images) blocks.push({ type: 'image', data: image.data, mimeType: image.mimeType });
    this.show({ t: 'user', text, context: text.startsWith('/') ? undefined : context?.label, images: images.length });
    this.queue.push({ text, blocks });
    this.sendState();
    if (!this.running) await this.drain();
  }

  /** Sends the queued messages, one turn each. */
  async drain() {
    this.running = true;
    this.sendState();
    const generation = this.generation;
    try {
      while (this.queue.length > 0) {
        const { text, blocks } = this.queue.shift();
        const agent = await this.ensureAgent();
        if (generation !== this.generation) return;
        this.sendState();
        this.remember(agent.sessionId, text);
        const { stopReason } = await agent.prompt(blocks);
        if (generation !== this.generation) return;
        this.show({ t: 'end', cancelled: stopReason === 'cancelled' });
      }
    } catch (error) {
      if (generation !== this.generation) return;
      this.queue = [];
      this.show({ t: 'end' });
      this.fail(error);
    } finally {
      if (generation === this.generation) {
        this.running = false;
        this.sendState();
      }
    }
  }

  stop() {
    this.queue = [];
    if (this.agent?.sessionId) this.agent.cancel();
    else this.agent?.dispose();
    this.sendState();
  }

  onUpdate(update) {
    if (this.replaying) return;
    const text = update.content?.text ?? '';
    switch (update.sessionUpdate) {
      case 'user_message_chunk':
        this.show({ t: 'user', text });
        break;
      case 'agent_message_chunk':
        this.show({ t: 'text', text });
        break;
      case 'agent_thought_chunk':
        this.show({ t: 'thought', text });
        break;
      case 'tool_call':
        this.show({
          t: 'tool',
          id: update.toolCallId,
          title: update.title,
          status: update.status,
          input: update.rawInput?.command ?? '',
          path: update.locations?.[0]?.path,
        });
        break;
      case 'tool_call_update': {
        const output = [];
        for (const item of update.content ?? []) {
          if (item.type === 'diff') {
            this.recordChange(item);
            output.push(`Changed ${vscode.workspace.asRelativePath(item.path, false)}`);
          } else if (item.content?.text) output.push(item.content.text);
        }
        const file = update.content?.find((item) => item.type === 'diff')?.path;
        this.show({ t: 'toolDone', id: update.toolCallId, status: update.status, output: output.join('\n'), file });
        break;
      }
    }
  }

  onPermission({ id, toolCall, options }) {
    const details = (toolCall.content ?? []).map((item) => item.content?.text).filter(Boolean);
    this.show({
      t: 'permission',
      id,
      title: toolCall.title,
      detail: [toolCall.rawInput?.command ?? JSON.stringify(toolCall.rawInput, null, 2), ...details].join('\n'),
      options,
    });
    if (!this.view?.visible) {
      vscode.window.showInformationMessage(`ene asks to run ${toolCall.title}`, 'Open Chat').then((choice) => {
        if (choice) vscode.commands.executeCommand('ene.open');
      });
    }
  }

  /** Ends the chat: the process, what is shown and the list of changes. */
  clear() {
    this.generation = {};
    this.agent?.dispose();
    this.agent = undefined;
    this.opening = undefined;
    this.resume = undefined;
    this.replaying = false;
    this.running = false;
    this.queue = [];
    this.events = [];
    this.changes.clear();
    this.changesUpdated();
    this.post({ t: 'reset', events: [] });
  }

  dispose() {
    this.agent?.dispose();
  }

  // ---- earlier chats

  remember(id, text) {
    const sessions = this.context.workspaceState.get('sessions', []);
    const known = sessions.find((session) => session.id === id);
    const title = known?.title ?? text.trim().split('\n')[0].slice(0, 80);
    const rest = sessions.filter((session) => session.id !== id);
    this.context.workspaceState.update('sessions', [{ id, title, when: Date.now() }, ...rest].slice(0, 100));
  }

  async history() {
    const sessions = this.context.workspaceState.get('sessions', []);
    if (sessions.length === 0) {
      vscode.window.showInformationMessage('No earlier ene chats in this folder.');
      return;
    }
    const items = sessions.map(({ id, title, when }) => ({
      label: title || id,
      description: new Date(when).toLocaleString(),
      id,
    }));
    const picked = await vscode.window.showQuickPick(items, { placeHolder: 'Open an earlier chat' });
    if (!picked) return;
    this.clear();
    const generation = this.generation;
    await vscode.commands.executeCommand('ene.open');
    this.track(this.start(picked.id));
    try {
      await this.opening;
    } catch (error) {
      if (generation === this.generation) this.fail(error);
    }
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

  async openFile(file, line) {
    const full = path.isAbsolute(file) ? file : path.join(workspaceFolder() ?? '', file);
    const position = new vscode.Position(Math.max(0, (line ?? 1) - 1), 0);
    await vscode.window.showTextDocument(vscode.Uri.file(full), {
      selection: line ? new vscode.Range(position, position) : undefined,
    });
  }

  recordChange({ path: file, oldText, newText }) {
    const known = this.changes.get(file);
    this.changes.set(file, { original: known ? known.original : (oldText ?? null), latest: newText });
    this.changesUpdated();
  }

  changesUpdated() {
    vscode.commands.executeCommand('setContext', 'ene.changedFiles', [...this.changes.keys()]);
    this.sendState();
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
      chat.clear();
      await vscode.commands.executeCommand('ene.open');
    },
    'ene.history': () => chat.history(),
    'ene.stop': () => chat.stop(),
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
      await chat.send(`Fix these problems:\n${problems}`);
    },
    'ene.openTerminal': () => {
      vscode.window.createTerminal({
        name: 'ene',
        shellPath: eneCommand(),
        shellArgs: eneArgs(),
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
