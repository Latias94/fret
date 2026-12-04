const { workspace } = require("vscode");

let client;

async function activate(context) {
    if (!workspace.isTrusted) {
        context.subscriptions.push(workspace.onDidGrantWorkspaceTrust(start));
        return;
    }
    await start();
}

async function start() {
    const config = workspace.getConfiguration("fret.lsp");
    if (client || !workspace.isTrusted || !config.get("enabled")) {
        return;
    }

    const { LanguageClient, TransportKind } = require("vscode-languageclient/node");
    const serverOptions = {
        command: config.get("path") || "fret-lsp",
        args: config.get("args", []),
        transport: TransportKind.stdio,
    };
    client = new LanguageClient("fret-lsp", "Fret Language Server", serverOptions, {
        documentSelector: [{ scheme: "file", language: "fret" }],
    });
    await client.start();
}

async function deactivate() {
    const running = client;
    client = undefined;
    await running?.dispose();
}

module.exports = { activate, deactivate };
