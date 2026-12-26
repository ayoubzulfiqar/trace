"use strict";

const vscode = require("vscode");
const { execFile } = require("child_process");
const path = require("path");

function getWorkspaceRoot() {
  const folders = vscode.workspace.workspaceFolders;
  return folders && folders.length > 0 ? folders[0].uri.fsPath : null;
}

function getBinary() {
  return vscode.workspace.getConfiguration("trace").get("binaryPath", "trace");
}

function callTraceTool(root, toolName, args) {
  const bin = getBinary();
  const input = [
    JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: { protocolVersion: "2025-06-18", clientInfo: { name: "vscode-trace" } },
    }),
    JSON.stringify({
      jsonrpc: "2.0",
      id: 2,
      method: "tools/call",
      params: { name: toolName, arguments: args },
    }),
  ].join("\n") + "\n";

  return new Promise((resolve, reject) => {
    const child = execFile(bin, ["serve", root], { maxBuffer: 8 * 1024 * 1024 }, (err, stdout, stderr) => {
      if (err && !stdout) {
        return reject(new Error(stderr || err.message));
      }
      for (const line of stdout.split(/\r?\n/)) {
        if (!line.trim()) continue;
        try {
          const msg = JSON.parse(line);
          if (msg.id === 2) {
            if (msg.error) return reject(new Error(msg.error.message || "RPC error"));
            const text = msg.result && msg.result.content && msg.result.content[0]
              ? msg.result.content[0].text
              : "{}";
            return resolve(JSON.parse(text));
          }
        } catch (_) {
          // ignore non-JSON log lines
        }
      }
      reject(new Error("missing response from trace serve"));
    });
    child.stdin.write(input);
    child.stdin.end();
  });
}

function fetchViolationCount(root) {
  const bin = getBinary();
  return new Promise((resolve) => {
    execFile(bin, ["check", "--root", root, "--json"], { maxBuffer: 4 * 1024 * 1024 }, (_err, stdout) => {
      try {
        const parsed = JSON.parse(stdout);
        resolve(typeof parsed.errors === "number" ? parsed.errors + (parsed.warnings || 0) : 0);
      } catch (_) {
        resolve(null);
      }
    });
  });
}

async function showJumpList(root, title, items) {
  if (!items || items.length === 0) {
    vscode.window.showInformationMessage(`trace: no ${title} found`);
    return;
  }
  const pick = await vscode.window.showQuickPick(
    items.map((it) => ({
      label: it.label,
      description: `${it.file}:${it.line}`,
      item: it,
    })),
    { placeHolder: `trace: select ${title}` }
  );
  if (!pick) return;
  const target = vscode.Uri.file(path.join(root, pick.item.file));
  const doc = await vscode.workspace.openTextDocument(target);
  const editor = await vscode.window.showTextDocument(doc);
  const pos = new vscode.Position(Math.max(0, (pick.item.line || 1) - 1), 0);
  editor.selection = new vscode.Selection(pos, pos);
  editor.revealRange(new vscode.Range(pos, pos));
}

function wordAtCursor() {
  const editor = vscode.window.activeTextEditor;
  if (!editor) return null;
  const range = editor.document.getWordRangeAtPosition(editor.selection.active);
  return range ? editor.document.getText(range) : null;
}

function activate(context) {
  const root = getWorkspaceRoot();
  const statusBar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 100);
  statusBar.command = "trace.checkViolations";
  context.subscriptions.push(statusBar);

  async function refreshStatus() {
    if (!root) return;
    const count = await fetchViolationCount(root);
    if (count === null) {
      statusBar.text = "$(warning) trace: unavailable";
    } else if (count === 0) {
      statusBar.text = "$(pass) trace: 0 violations";
    } else {
      statusBar.text = `$(error) trace: ${count} violation${count === 1 ? "" : "s"}`;
    }
    statusBar.show();
  }

  refreshStatus();
  context.subscriptions.push(vscode.workspace.onDidSaveTextDocument(() => refreshStatus()));

  context.subscriptions.push(
    vscode.commands.registerCommand("trace.checkViolations", async () => {
      await refreshStatus();
      vscode.window.showInformationMessage(statusBar.text);
    })
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("trace.findCallers", async () => {
      if (!root) return;
      const sym = wordAtCursor() || (await vscode.window.showInputBox({ prompt: "Symbol name" }));
      if (!sym) return;
      try {
        const res = await callTraceTool(root, "find_callers", { symbol: sym });
        const items = (res.callers || []).map((c) => ({
          label: c.caller || "<module>",
          file: c.file,
          line: c.line,
        }));
        await showJumpList(root, `callers of ${sym}`, items);
      } catch (e) {
        vscode.window.showErrorMessage(`trace findCallers failed: ${e.message}`);
      }
    })
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("trace.findCallees", async () => {
      if (!root) return;
      const sym = wordAtCursor() || (await vscode.window.showInputBox({ prompt: "Symbol name" }));
      if (!sym) return;
      try {
        const res = await callTraceTool(root, "find_callees", { symbol: sym });
        const items = (res.callees || []).map((c) => ({
          label: c.callee,
          file: c.file,
          line: c.line,
        }));
        await showJumpList(root, `callees of ${sym}`, items);
      } catch (e) {
        vscode.window.showErrorMessage(`trace findCallees failed: ${e.message}`);
      }
    })
  );

  context.subscriptions.push(
    vscode.languages.registerHoverProvider({ scheme: "file" }, {
      async provideHover(document, position) {
        if (!root) return null;
        const range = document.getWordRangeAtPosition(position);
        if (!range) return null;
        const word = document.getText(range);
        if (!word || word.length < 3) return null;
        try {
          const [callersRes, calleesRes] = await Promise.all([
            callTraceTool(root, "find_callers", { symbol: word }),
            callTraceTool(root, "find_callees", { symbol: word }),
          ]);
          const callers = callersRes.callers || [];
          const callees = calleesRes.callees || [];
          if (callers.length === 0 && callees.length === 0) return null;
          const md = new vscode.MarkdownString();
          md.appendMarkdown(`**trace** \`${word}\` — ${callers.length} caller(s), ${callees.length} callee(s)\n\n`);
          if (callers.length > 0) {
            md.appendMarkdown(`Callers: ${callers.slice(0, 5).map((c) => `\`${c.caller}\``).join(", ")}\n\n`);
          }
          if (callees.length > 0) {
            md.appendMarkdown(`Callees: ${callees.slice(0, 5).map((c) => `\`${c.callee}\``).join(", ")}`);
          }
          return new vscode.Hover(md);
        } catch (_) {
          return null;
        }
      },
    })
  );
}

function deactivate() {}

module.exports = { activate, deactivate, callTraceTool };
