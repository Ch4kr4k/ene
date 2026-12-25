# ene for VS Code and RSCode

A chat with ene in the side bar. ene itself must be installed; the extension
starts `ene acp serve` in the open folder.

- **Chat:** streamed replies, thinking, tool calls, and approval buttons.
  Messages sent during a turn are queued. Slash commands such as `/compact`
  work as in the terminal. Paste a picture to attach it.
- **Context:** the open file, or the selected text, goes with each message.
  Click its name under the input to leave it out.
- **Changes:** every file ene edits is listed with **Keep** and **Revert**;
  click the name to see the diff. ene edits files directly, so these act on
  edits already made. Changes made by shell commands are not listed.
- **Errors:** **Fix with ene** is in the quick-fix menu.

| Command | Keys |
|---|---|
| ene: Open Chat | Ctrl+Alt+E |
| ene: Add File or Selection to Chat | Ctrl+Alt+K |
| ene: New Chat, Open an Earlier Chat, Review Changes, Open in Terminal, Show Log | |

Settings: `ene.command`, `ene.model`, `ene.permissionMode`, `ene.env`.

Install from the repository, naming your editor's command:

```bash
scripts/build-vscode-extension.sh --install code
```

Tests: `node --test editors/vscode/test/extension.test.js`.
