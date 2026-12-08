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
    const subscriptions = [];
    let clientImports = 0;
    let grantTrust;
    const workspace = {
        isTrusted,
        onDidGrantWorkspaceTrust(listener) {
            grantTrust = listener;
            return { dispose() { grantTrust = undefined; } };
        },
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
    return {
        activate: () => module.exports.activate({ subscriptions }),
        deactivate: module.exports.deactivate,
        async grantTrust() {
            workspace.isTrusted = true;
            await grantTrust?.();
        },
        starts, disposals, clientImports: () => clientImports,
    };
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

test("granting workspace trust starts an enabled server once", async () => {
    const client = extension(false, { enabled: true });
    await client.activate();
    assert.equal(client.clientImports(), 0);
    await client.grantTrust();
    await client.activate();
    assert.equal(client.starts.length, 1);
    assert.equal(client.clientImports(), 1);
    await client.deactivate();
    await client.deactivate();
    assert.deepEqual(client.disposals, ["fret-lsp"]);
});

const grammar = require("./syntaxes/fret.tmLanguage.json");
const code = grammar.repository.code.patterns.filter((pattern) => pattern.match);

function firstMatch(text) {
    const matches = code.flatMap((pattern) => {
        const result = new RegExp(pattern.match).exec(text);
        return result ? [{ pattern, result }] : [];
    });
    return matches.sort((a, b) => a.result.index - b.result.index)[0];
}

test("the grammar scopes revision headers and finalized Fret constructs", () => {
    for (const revision of ["0", "1", "18446744073709551616"]) {
        const { pattern, result } = firstMatch(`@fret(${revision}) // header`);
        assert.equal(pattern.captures[3].name, "constant.numeric.version.fret");
        assert.equal(result[3], revision);
    }
    for (const [line, scope, lexeme] of [
        ["export enum Status { Idle, Failed(String) }", "keyword.declaration.fret", "export enum"],
        ["export struct Update { value: u64 }", "keyword.declaration.fret", "export struct"],
        ['export import "types.fret" as types', "keyword.declaration.fret", "export import"],
        ["@style-facts { editing: Bool }", "storage.modifier.directive.fret", "@style-facts"],
        ["@fact(editing, true)", "storage.modifier.directive.fret", "@fact"],
        ["choreography changes(status) {", "keyword.declaration.fret", "choreography"],
        ["from Idle -> Active {", "keyword.control.fret", "from"],
        ["-> Active", "keyword.operator.fret", "->"],
        ["handoff: wait-exit", "keyword.control.fret", "handoff"],
        ["recover 0", "keyword.operator.fret", "recover"],
        ["out valid: Bool = true", "keyword.declaration.fret", "out"],
        ["let previous = current", "keyword.declaration.fret", "let"],
        ["export(package) fn width() -> Length", "keyword.declaration.fret", "export(package) fn"],
        ["let: 1", "entity.other.attribute-name.fret", "let"],
        ["else-mode: \"wide\"", "entity.other.attribute-name.fret", "else-mode"],
        ["on", "keyword.control.fret", "on"],
        ["=> emit self::click()", "keyword.operator.fret", "=>"],
        ["<=>? content", "keyword.operator.fret", "<=>?"],
        ["inout! content", "storage.modifier.fret", "inout!"],
        ["forward root: Props<Layout>", "keyword.declaration.fret", "forward root"],
        ["root { opacity: 1 }", "keyword.declaration.fret", "root"],
        ["::part(footer)", "meta.selector.part.fret", "::part(footer)"],
        ["&ref::part(footer)", "meta.selector.part.fret", "&ref::part(footer)"],
        ...["start", "end", "top-start", "top-end", "bottom-start", "bottom-end"].map((edge) => [
            `radius-${edge}: 8px`, "entity.other.attribute-name.fret", `radius-${edge}`,
        ]),
        ...["row", "col", "grid", "spacer"].map((tag) => [`${tag} {}`, "support.class.fret", tag]),
    ]) {
        const { pattern, result } = firstMatch(line);
        assert.equal(pattern.name, scope, line);
        assert.equal(result[0], lexeme, line);
    }
});

test("the editor recognizes a v1 header and shares the grammar's scope", () => {
    const { languages: [language], grammars: [contribution] } = require("./package.json").contributes;
    const firstLine = new RegExp(language.firstLine);
    assert.ok(firstLine.test("\uFEFF@fret(1) // Fret module"));
    assert.ok(firstLine.test("  @fret(1) /* Fret module */"));
    assert.ok(!firstLine.test("@fret(1) template App {}"));
    assert.ok(!firstLine.test("@fret(01)"));
    assert.equal(contribution.language, language.id);
    assert.equal(contribution.scopeName, grammar.scopeName);
    assert.deepEqual(language.extensions, [".fret"]);
});
