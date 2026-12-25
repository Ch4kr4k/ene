'use strict';
// One `ene acp serve` process: JSON-RPC 2.0, one message per line.
const { spawn } = require('node:child_process');
const { EventEmitter } = require('node:events');
const { StringDecoder } = require('node:string_decoder');

/**
 * Events: `update` (a session/update's update), `permission` ({ id, toolCall,
 * options }), `log` (text), `exit` (reason).
 */
class Agent extends EventEmitter {
  constructor({ command, args, cwd, env }) {
    super();
    this.nextId = 1;
    this.pending = new Map();
    this.permissions = new Set();
    this.stderrTail = '';
    this.closed = false;
    this.sessionId = undefined;
    // Started directly, not through a login shell: what a shell's startup
    // files print or read would break the message stream.
    this.child = spawn(command, args, { cwd, env, stdio: ['pipe', 'pipe', 'pipe'] });
    this.child.on('error', (error) => this.#close(`could not start ${command}: ${error.message}`));
    this.child.on('close', (code, signal) => {
      const tail = this.stderrTail.trim().split('\n').slice(-5).join('\n');
      this.#close(`ene exited (${signal ?? `code ${code}`})${tail ? `\n${tail}` : ''}`);
    });
    this.child.stdin.on('error', () => {});
    const decoder = new StringDecoder('utf8');
    let buffer = '';
    this.child.stdout.on('data', (data) => {
      buffer += decoder.write(data);
      const lines = buffer.split('\n');
      buffer = lines.pop();
      for (const line of lines) this.#line(line);
    });
    this.child.stderr.setEncoding('utf8');
    this.child.stderr.on('data', (text) => {
      this.stderrTail = (this.stderrTail + text).slice(-4000);
      this.emit('log', text);
    });
  }

  #close(reason) {
    if (this.closed) return;
    this.closed = true;
    for (const { reject } of this.pending.values()) reject(new Error(reason));
    this.pending.clear();
    this.permissions.clear();
    this.emit('exit', reason);
  }

  #line(line) {
    if (!line.trim()) return;
    let message;
    try {
      message = JSON.parse(line);
    } catch {
      this.emit('log', `not a protocol message: ${line}\n`);
      return;
    }
    if (message.method === 'session/update') {
      this.emit('update', message.params.update);
    } else if (message.method === 'session/request_permission') {
      this.permissions.add(message.id);
      this.emit('permission', { id: message.id, ...message.params });
    } else if (message.method !== undefined) {
      if (message.id !== undefined) {
        this.#send({ id: message.id, error: { code: -32601, message: 'method not found' } });
      }
    } else if (this.pending.has(message.id)) {
      const { resolve, reject } = this.pending.get(message.id);
      this.pending.delete(message.id);
      if (message.error) reject(new Error(message.error.message));
      else resolve(message.result);
    }
  }

  #send(message) {
    if (!this.closed) this.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', ...message })}\n`);
  }

  request(method, params) {
    if (this.closed) return Promise.reject(new Error('ene is not running'));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.#send({ id, method, params });
    });
  }

  /** Starts a session in `cwd`, or loads the earlier one named `load`. */
  async open(cwd, load, clientInfo) {
    await this.request('initialize', { protocolVersion: 1, clientInfo, clientCapabilities: {} });
    if (load) {
      await this.request('session/load', { sessionId: load, cwd, mcpServers: [] });
      this.sessionId = load;
    } else {
      this.sessionId = (await this.request('session/new', { cwd, mcpServers: [] })).sessionId;
    }
    return this.sessionId;
  }

  prompt(blocks) {
    return this.request('session/prompt', { sessionId: this.sessionId, prompt: blocks });
  }

  /** Answers a permission request; no `optionId` means it was cancelled. */
  answer(id, optionId) {
    if (!this.permissions.delete(id)) return false;
    const outcome = optionId ? { outcome: 'selected', optionId } : { outcome: 'cancelled' };
    this.#send({ id, result: { outcome } });
    return true;
  }

  cancel() {
    this.#send({ method: 'session/cancel', params: { sessionId: this.sessionId } });
    for (const id of [...this.permissions]) this.answer(id);
  }

  /**
   * Closes stdin, on which ene stops its turn and exits by itself (and stops
   * a model server it started); terminates it if it does not.
   */
  dispose() {
    this.removeAllListeners();
    this.#close('stopped');
    this.child.stdin.end();
    const timer = setTimeout(() => this.child.kill('SIGTERM'), 10_000);
    timer.unref?.();
    this.child.once('close', () => clearTimeout(timer));
  }
}

module.exports = { Agent };
