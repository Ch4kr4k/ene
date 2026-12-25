'use strict';
// Stands in for `ene acp serve`: one turn that writes a file and asks first.
const fs = require('node:fs');
const path = require('node:path');
const send = (message) => process.stdout.write(`${JSON.stringify({ jsonrpc: '2.0', ...message })}\n`);
const update = (value) => send({ method: 'session/update', params: { sessionId: 's1', update: value } });
let cwd;
let prompt;
console.log('a line that is not JSON');
require('node:readline').createInterface({ input: process.stdin }).on('line', (line) => {
  const { id, method, params, result } = JSON.parse(line);
  if (method === 'initialize') send({ id, result: { protocolVersion: 1 } });
  else if (method === 'session/new') {
    cwd = params.cwd;
    send({ id, result: { sessionId: 's1' } });
  } else if (method === 'session/load') {
    update({ sessionUpdate: 'user_message_chunk', content: { type: 'text', text: 'earlier' } });
    send({ id, result: {} });
  } else if (method === 'session/cancel') send({ id: prompt, result: { stopReason: 'cancelled' } });
  else if (method === 'session/prompt') {
    prompt = id;
    if (params.prompt[0].text === 'crash') process.exit(3);
    if (params.prompt[0].text === 'wait') return;
    update({ sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: JSON.stringify(params.prompt) } });
    update({ sessionUpdate: 'tool_call', toolCallId: 'c1', title: 'edit_file: a.txt', status: 'in_progress', rawInput: {} });
    send({
      id: 77,
      method: 'session/request_permission',
      params: { toolCall: { title: 'edit_file: a.txt', rawInput: {} }, options: [{ optionId: 'allow', name: 'Allow once', kind: 'allow_once' }] },
    });
  } else if (id === 77) {
    if (result.outcome.optionId === 'allow') {
      const file = path.join(cwd, 'a.txt');
      const oldText = fs.readFileSync(file, 'utf8');
      fs.writeFileSync(file, 'new\n');
      update({
        sessionUpdate: 'tool_call_update', toolCallId: 'c1', status: 'completed',
        content: [{ type: 'diff', path: file, oldText, newText: 'new\n' }],
      });
    }
    send({ id: prompt, result: { stopReason: 'end_turn' } });
  }
});
