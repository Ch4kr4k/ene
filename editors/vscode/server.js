'use strict';
// The `ene --web` server the panel shows: started here, or joined when one is
// already running. Its page is not framed (the server forbids that): the
// extension fetches it and relays its requests, with the access cookie.
const { spawn } = require('node:child_process');
const http = require('node:http');
const { StringDecoder } = require('node:string_decoder');

const STARTED = /ene web is (already )?running at (http:\/\/\S+)/;
const START_TIMEOUT = 30_000;

class Server {
  /** Starts `ene --web`, or finds the one running. `log` gets its output. */
  static async start({ command, env, cwd, log }) {
    const server = new Server();
    const link = await new Promise((resolve, reject) => {
      // Its own process group: `command` may be a launcher script.
      const child = spawn(command, ['--web', '--no-open'], { cwd, env, detached: true, stdio: ['ignore', 'pipe', 'pipe'] });
      server.child = child;
      let output = '';
      const timer = setTimeout(() => {
        server.stop();
        reject(new Error(`ene --web did not start in ${START_TIMEOUT / 1000} s\n${output.slice(-2000)}`));
      }, START_TIMEOUT);
      const read = (text) => {
        log(text.replace(/token=\w+/g, 'token=…'));
        if (server.base) return;
        output += text;
        // Whole lines only: the link may come in pieces.
        const match = STARTED.exec(output.slice(0, output.lastIndexOf('\n') + 1));
        if (!match) return;
        clearTimeout(timer);
        server.base = new URL('/', match[2]);
        resolve(match[2]);
      };
      for (const stream of [child.stdout, child.stderr]) {
        stream.setEncoding('utf8');
        stream.on('data', read);
      }
      child.on('error', (error) => {
        clearTimeout(timer);
        server.child = undefined;
        reject(new Error(`could not start ${command}: ${error.message}`));
      });
      child.on('close', (code, signal) => {
        clearTimeout(timer);
        server.child = undefined;
        reject(new Error(`ene exited (${signal ?? `code ${code}`})\n${output.trim().split('\n').slice(-5).join('\n')}`));
      });
    });
    const { pathname, search } = new URL(link);
    const { headers, status } = await server.request('GET', pathname + search);
    server.cookie = headers['set-cookie']?.[0].split(';')[0];
    if (!server.cookie) {
      server.stop();
      throw new Error(`ene --web refused its own link (HTTP ${status})`);
    }
    return server;
  }

  #open(method, path, headers, onResponse) {
    return http.request(new URL(path, this.base), {
      method,
      agent: false,
      headers: { ...headers, ...(this.cookie && { Cookie: this.cookie }) },
    }, onResponse);
  }

  request(method, path, headers = {}, body = undefined) {
    return new Promise((resolve, reject) => {
      const request = this.#open(method, path, headers, (response) => {
        const chunks = [];
        response.on('data', (chunk) => chunks.push(chunk));
        response.on('error', reject);
        response.on('end', () => resolve({
          status: response.statusCode,
          statusText: response.statusMessage,
          headers: response.headers,
          body: Buffer.concat(chunks),
        }));
      });
      request.on('error', reject);
      request.end(body);
    });
  }

  async text(path) {
    const { status, body } = await this.request('GET', path);
    if (status !== 200) throw new Error(`ene --web: HTTP ${status} for ${path}`);
    return body.toString('utf8');
  }

  async post(path, value) {
    const headers = { 'Content-Type': 'application/json', 'X-Ene': '1' };
    const { status, body } = await this.request('POST', path, headers, JSON.stringify(value));
    if (status !== 200) throw new Error(`ene --web: HTTP ${status} for ${path}`);
    return JSON.parse(body.toString('utf8'));
  }

  /**
   * Follows the event stream; `onEvent` gets each event's JSON text and
   * `onClose` is called once when it ends. Returns a function that ends it.
   */
  events(onEvent, onClose) {
    let closed = false;
    const close = () => {
      if (closed) return;
      closed = true;
      onClose();
    };
    const request = this.#open('GET', '/api/events', { Accept: 'text/event-stream' }, (response) => {
      const decoder = new StringDecoder('utf8');
      let buffer = '';
      response.on('data', (chunk) => {
        buffer += decoder.write(chunk);
        const lines = buffer.split('\n');
        buffer = lines.pop();
        // ene sends each event as one `data:` line.
        for (const line of lines) if (!closed && line.startsWith('data:')) onEvent(line.slice(5).trim());
      });
      response.on('close', close);
      response.on('error', close);
    });
    request.on('error', close);
    request.end();
    return () => {
      closed = true;
      request.destroy();
    };
  }

  /** Stops the server if it was started here (as Ctrl+C does). */
  stop() {
    if (!this.child) return;
    try {
      process.kill(-this.child.pid, 'SIGINT');
    } catch {
      // It has ended already.
    }
  }
}

module.exports = { Server };
