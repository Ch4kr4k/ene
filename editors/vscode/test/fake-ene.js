'use strict';
// Stands in for `ene --web`: the page's files and the part of the API the
// extension touches itself. A message writes a file, or ends the server.
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');

const chats = [];
const streams = new Set();
const emit = (event) => {
  for (const stream of streams) stream.write(`data: ${JSON.stringify(event)}\n\n`);
};
const json = (response, value) => response.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(value));

const server = http.createServer(async (request, response) => {
  const { pathname, search } = new URL(request.url, 'http://x');
  if (search === '?token=abc') return response.writeHead(303, { 'Set-Cookie': 'ene_web=abc; Path=/', Location: '/' }).end();
  if (request.headers.cookie !== 'ene_web=abc') return response.writeHead(401).end();
  let body = '';
  for await (const chunk of request) body += chunk;
  if (request.method === 'POST' && request.headers['x-ene'] !== '1') return response.writeHead(403).end();
  if (pathname === '/') return response.end('<html><body class="dark"><main id="main">app</main></body></html>');
  if (/^\/(app|hl)\.(css|js)$/.test(pathname)) return response.end(`/* ${pathname} */ "</script>"`);
  if (pathname === '/api/state') return json(response, { chats, prefs: { sidebar_hidden: false, light_theme: false } });
  if (pathname === '/api/events') {
    streams.add(response.writeHead(200, { 'Content-Type': 'text/event-stream' }));
    return emit({ t: 'hello' });
  }
  if (pathname === '/api/chat/new') {
    chats.push({ id: chats.length + 1, session_path: null, ...JSON.parse(body) });
    return json(response, { ok: true, id: chats.length });
  }
  if (pathname === '/api/chat/open') {
    chats.push({ id: 7, session_path: JSON.parse(body).path });
    return json(response, { ok: true, id: 7 });
  }
  if (pathname.endsWith('/send')) {
    const { text } = JSON.parse(body);
    if (text === 'crash') process.exit(3);
    const chat = chats[0];
    chat.session_path = '/s.jsonl';
    emit({ t: 'chat', id: chat.id, meta: chat });
    const file = path.join(chat.cwd, 'a.txt');
    const old = fs.readFileSync(file, 'utf8');
    fs.writeFileSync(file, 'new\n');
    emit({ t: 'change', id: 99, path: '/another/window', old: '', new: '' });
    emit({ t: 'change', id: chat.id, path: file, old, new: 'new\n' });
  }
  return json(response, { ok: true, got: body });
});
server.listen(0, '127.0.0.1', () => {
  console.error('a launcher says something first');
  console.error(`ene web is running at http://127.0.0.1:${server.address().port}/?token=abc`);
});
process.on('SIGINT', () => process.exit(0));
