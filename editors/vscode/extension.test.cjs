const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const { compileFunction } = require("node:vm");

const filename = join(__dirname, "extension.js");
const load = compileFunction(readFileSync(filename, "utf8"), ["require", "module"], { filename });
const stdio = Symbol("stdio");

function extension(isTrusted, settings) {
    const starts = [];
    const disposals = [];
    let clientImports = 0;
    const workspace = {
        isTrusted,
        getConfiguration(section) {
            assert.equal(section, "fret.lsp");
            return { get: (key, fallback) => settings[key] ?? fallback };
        },
    };
    class LanguageClient {
        constructor(id, _name, server, options) {
            this.launch = { id, server, options };
        }

        async start() {
            starts.push(this.launch);
        }

        async dispose() {
            disposals.push(this.launch.id);
        }
    }
    const module = { exports: {} };
    load((name) => {
        if (name === "vscode") {
            return { workspace };
        }
        assert.equal(name, "vscode-languageclient/node");
        clientImports += 1;
        return { LanguageClient, TransportKind: { stdio } };
    }, module);
    return { ...module.exports, starts, disposals, clientImports: () => clientImports };
}

test("trusted enabled workspaces start the configured stdio client and dispose it", async () => {
    for (const [settings, command, args] of [
        [{ enabled: true }, "fret-lsp", []],
        [{ enabled: true, path: "custom-fret-lsp", args: ["--custom"] }, "custom-fret-lsp", ["--custom"]],
    ]) {
        const client = extension(true, settings);
        await client.activate();
        assert.equal(client.clientImports(), 1);
        assert.deepEqual(client.starts, [{
            id: "fret-lsp",
            server: { command, args, transport: stdio },
            options: { documentSelector: [{ scheme: "file", language: "fret" }] },
        }]);
        await client.deactivate();
        assert.deepEqual(client.disposals, ["fret-lsp"]);
    }
});

test("untrusted and disabled workspaces leave the language client unloaded", async () => {
    for (const [trusted, enabled] of [[false, true], [true, false], [false, false]]) {
        const client = extension(trusted, { enabled });
        await client.activate();
        await client.deactivate();
        assert.equal(client.clientImports(), 0);
        assert.deepEqual(client.starts, []);
        assert.deepEqual(client.disposals, []);
    }
});
