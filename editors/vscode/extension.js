const { workspace } = require("vscode");

let client;

async function activate() {
    const config = workspace.getConfiguration("fret.lsp");
    if (!workspace.isTrusted || !config.get("enabled")) {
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
    await client?.dispose();
}

module.exports = { activate, deactivate };
