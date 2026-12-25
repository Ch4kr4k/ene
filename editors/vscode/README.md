# ene for VS Code and RSCode

The ene web app in the side bar. ene itself must be installed; the extension
starts `ene --web`, or uses the one already running.

- **Everything the web app has:** the model, chats, projects, approvals,
  attachments, and Settings for tools, MCP servers, skills and tasks.
- **Context:** the open file, or the selected text, goes with each message.
  Click its name under the message box to leave it out.
- **Changes:** every file ene edits is listed with **Keep** and **Revert**;
  click the name to see the diff. ene edits files directly, so these act on
  edits already made. Changes made by shell commands are not listed.
- **Errors:** **Fix with ene** is in the quick-fix menu.

| Command | Keys |
|---|---|
| ene: Open Chat | Ctrl+Alt+E |
| ene: Add File or Selection to Chat | Ctrl+Alt+K |
| ene: New Chat, Show Chats, Settings, Review Changes, Open in Terminal, Show Log | |

Settings: `ene.command`, `ene.env`.

Install from the repository, naming your editor's command:

```bash
scripts/build-vscode-extension.sh --install code
```

Tests: `node --test editors/vscode/test/extension.test.js`.
