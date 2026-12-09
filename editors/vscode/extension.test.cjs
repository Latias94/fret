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
const { repository } = grammar;

// TextMate resolves an end backreference against the opening match, not the end regex.
function endRegex(rule, begin) {
    return new RegExp(rule.end.replace(/\\([1-9][0-9]*)/g, (_, index) => {
        assert.ok(begin[index] !== undefined, `missing begin capture ${index}`);
        return begin[index].replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    }));
}

function* startingRules(rule) {
    if (rule.include) {
        yield* startingRules(repository[rule.include.slice(1)]);
    } else if (rule.match || rule.begin) {
        yield rule;
    } else {
        for (const child of rule.patterns) yield* startingRules(child);
    }
}

function firstMatch(context, text) {
    let best;
    for (const rule of startingRules({ patterns: repository[context].patterns })) {
        const result = new RegExp(rule.match ?? rule.begin).exec(text);
        if (result && (!best || result.index < best.result.index)) best = { rule, result };
    }
    if (!best) return [];
    const { rule, result } = best;
    return [[rule.name, result[0]], ...Object.entries(rule.captures ?? rule.beginCaptures ?? {})
        .filter(([index]) => result[index] !== undefined)
        .map(([index, capture]) => [capture.name, result[index]])];
}

function expectScope(context, text, scope, lexeme) {
    assert.ok(firstMatch(context, text).some(([name, value]) => name === scope && value === lexeme),
        `${JSON.stringify(text)} should scope ${JSON.stringify(lexeme)} as ${scope}`);
}

function excludeScope(context, text, scope) {
    assert.ok(!firstMatch(context, text).some(([name]) => name === scope),
        `${JSON.stringify(text)} should have no ${scope} at its first token`);
}

test("TextMate rules have valid includes, capture indices and compilable regexes", () => {
    function checkCaptures(captures, regex) {
        const captureCount = new RegExp(`(?:${regex})|`).exec("").length - 1;
        for (const [key, capture] of Object.entries(captures ?? {})) {
            assert.match(key, /^(?:0|[1-9][0-9]*)$/);
            assert.ok(Number(key) <= captureCount, `capture ${key} exceeds ${regex}`);
            assert.match(capture.name, /\.fret$/);
        }
    }

    function checkRule(rule) {
        assert.equal([rule.include, rule.match, rule.begin, rule.begin || rule.match ? null : rule.patterns]
            .filter(Boolean).length, 1, JSON.stringify(rule));
        assert.equal(typeof rule.begin, typeof rule.end);
        if (rule.include) {
            assert.match(rule.include, /^#[a-z-]+$/);
            assert.ok(Object.hasOwn(repository, rule.include.slice(1)), rule.include);
        }
        for (const key of ["match", "begin", "end"]) {
            if (rule[key]) assert.doesNotThrow(() => new RegExp(rule[key]), rule[key]);
        }
        if (rule.name) assert.match(rule.name, /\.fret$/);
        if (rule.match) checkCaptures(rule.captures, rule.match);
        if (rule.begin) {
            checkCaptures(rule.beginCaptures, rule.begin);
            checkCaptures(rule.endCaptures, rule.end);
        }
        if (rule.patterns) {
            assert.ok(Array.isArray(rule.patterns));
            rule.patterns.forEach(checkRule);
        }
    }

    assert.equal(grammar.scopeName, "source.fret");
    assert.deepEqual(grammar.fileTypes, ["fret"]);
    grammar.patterns.forEach(checkRule);
    Object.values(repository).forEach(checkRule);
});

test("VS Code associates only .fret and recognizes the exact v1 first-line hint", () => {
    const { contributes, activationEvents } = require("./package.json");
    const { languages: [language], grammars: [contribution] } = contributes;
    const firstLine = new RegExp(language.firstLine);
    for (const line of ["@fret(1)", "\uFEFF@fret(1) // Fret module", "\t@fret(1) /* Fret module */"]) {
        assert.match(line, firstLine);
    }
    for (const line of ["@fret(01)", "@fret(2)", "@fret (1)", "@fret(1) component App() {}",
        "@fret(1) /* note */ component App() {}", "\uFEFF\uFEFF@fret(1)"]) {
        assert.doesNotMatch(line, firstLine);
    }
    assert.equal(contributes.languages.length, 1);
    assert.equal(contribution.language, language.id);
    assert.equal(contribution.scopeName, grammar.scopeName);
    assert.deepEqual(language.extensions, [".fret"]);
    assert.deepEqual(activationEvents, ["onLanguage:fret"]);
});

test("formatting is available through the existing opt-in language server", () => {
    const { contributes } = require("./package.json");
    const enabled = contributes.configuration.properties["fret.lsp.enabled"];
    assert.equal(enabled.default, false);
    assert.match(enabled.markdownDescription, /\bFormat Document\b.*`fret fmt`/);
});

test("the opt-in manifest schema describes package and workspace tables", () => {
    const schema = require("./schemas/fret.schema.json");
    const { contributes, extensionDependencies } = require("./package.json");
    assert.ok(!contributes.jsonValidation);
    assert.ok(!extensionDependencies?.length);
    assert.equal(schema.$schema, "http://json-schema.org/draft-04/schema#");
    assert.equal(schema.type, "object");
    assert.equal(schema.additionalProperties, false);
    assert.deepEqual(schema.anyOf, [{ required: ["package"] }, { required: ["workspace"] }]);
    assert.deepEqual(schema.properties.package.properties.role.enum, ["app", "library", "mod"]);
    assert.deepEqual(schema.properties.mod.required, ["target", "target_version"]);
    function checkReferences(value) {
        if (!value || typeof value !== "object") return;
        if (value.$ref) {
            const [, name] = /^#\/definitions\/([a-z-]+)$/.exec(value.$ref) ?? [];
            assert.ok(Object.hasOwn(schema.definitions, name), value.$ref);
        }
        for (const pattern of Object.keys(value.patternProperties ?? {})) new RegExp(pattern);
        for (const child of Object.values(value)) checkReferences(child);
    }
    checkReferences(schema);
});

test("the revision header is separate from directive and declaration scopes", () => {
    const { begin, end, endCaptures } = repository.preamble;
    const opener = new RegExp(begin.replace("\\A", "^"));
    assert.equal(opener.exec("\uFEFF@fret(1)")[0], "\uFEFF");
    const close = new RegExp(end);
    const match = close.exec("  @fret(1) // module");
    assert.equal(match[1], "@fret");
    assert.equal(match[3], "1");
    assert.equal(endCaptures[3].name, "constant.numeric.version.fret");
    for (const invalid of ["@fret(01)", "@fret(2)", "@fret (1)", "@fret(1) let x = 1"]) {
        assert.equal(close.exec(invalid)[1], undefined, invalid);
    }
    excludeScope("code", "@fret(1)", "storage.modifier.directive.fret");
    expectScope("code", "@mod override game::Inventory", "keyword.declaration.fret", "@mod");
    expectScope("code", "@mod override game::Inventory", "keyword.control.fret", "override");
});

test("only the seventeen built-in parenthesized directives get directive scope", () => {
    const directives = ["virtual", "container", "portal_host", "portal", "anchor_to", "attach_to",
        "visual_from", "theme", "transition", "animation", "focus", "input_seat", "material",
        "shortcut", "bounded", "deprecated", "story"];
    const scope = "storage.modifier.directive.fret";
    for (const name of directives) {
        expectScope("code", `@${name} (`, scope, `@${name}`);
        excludeScope("code", `@${name} {`, scope);
        excludeScope("code", `@${name}_extra()`, scope);
    }
    for (const name of ["fret", "mod", "wraps", "split_scope", "cue", "animate", "key", "id",
        "style-facts", "fact", "class", "part", "unknown"]) {
        excludeScope("code", `@${name}()`, scope);
    }
});

test("the nineteen structural words and three scalar literals respect value-name positions", () => {
    const reserved = ["let", "if", "else", "match", "for", "in", "when", "as", "part", "export",
        "override", "slot", "fill", "on", "set", "emit", "provide", "consume", "command_context"];
    for (const word of reserved) {
        expectScope("code", word, "keyword.control.fret", word);
        expectScope("code", `${word}: 0`, "entity.other.attribute-name.fret", word);
        expectScope("code", `.${word}`, "constant.other.enum.fret", word);
        excludeScope("code", `${word}_name`, "keyword.control.fret");
    }
    for (const word of ["true", "false", "null"]) {
        expectScope("code", word, "constant.language.fret", word);
        excludeScope("code", `.${word}`, "constant.other.enum.fret");
        excludeScope("code", `.${word}`, "constant.language.fret");
        excludeScope("code", `${word}_name`, "constant.language.fret");
    }
    for (const word of ["auto", "state", "event", "theme", "wraps", "write_intent"]) {
        excludeScope("code", word, "keyword.control.fret");
        excludeScope("code", word, "constant.language.fret");
    }
});

test("contextual declarations, modifiers and clauses use their syntactic positions", () => {
    for (const [keyword, text] of [
        ["import", 'import { Item, count as amount } from "types.fret"'],
        ["enum", "enum Status { Idle, Failed(String) }"],
        ["struct", "struct Update { value: u64 }"],
        ["type", "type Value = Secret<Number?>"],
        ["const", "const x: Int = 0"],
        ["context", "context theme: Theme"],
        ["fn", "fn size() -> Number"],
        ["tokens", "tokens StudioTokens as st {"],
        ["theme", "theme dusk for StudioTokens extends light {"],
        ["extern", "extern readonly secret active: String"],
        ["action", "action press()"],
        ["state", "state count: Int = 0"],
        ["computed", "computed ready: Bool = true"],
        ["skin", "skin Base {"],
        ["keyframes", "keyframes enter {"],
        ["keymap", "keymap Global {"],
        ["choreography", "choreography appear(status) {"],
        ["component", "component Panel() wraps ui::Panel {"],
        ["event", "event opened()"],
        ["out", "out count: Int = 0"],
    ]) {
        expectScope("code", text, "keyword.declaration.fret", keyword);
        expectScope("code", `${keyword}: 0`, "entity.other.attribute-name.fret", keyword);
        excludeScope("code", `${keyword}()`, "keyword.declaration.fret");
    }
    expectScope("code", "export(package) extern scene: Scene", "storage.modifier.fret", "package");
    expectScope("code", "wraps ui::Panel {", "keyword.control.fret", "wraps");
    expectScope("code", "emit write_intent(channel, 1)", "keyword.control.fret", "write_intent");
    expectScope("code", "inout! value: Number", "storage.modifier.fret", "inout");
    expectScope("code", "extern readonly secret active: String", "storage.modifier.fret", "secret");
    expectScope("code", "Secret<List<Int>>", "support.type.fret", "Secret");
    for (const name of ["wraps", "write_intent", "using", "key", "readonly", "secret", "inout", "extends"]) {
        expectScope("code", `${name}: 0`, "entity.other.attribute-name.fret", name);
        excludeScope("code", `${name}()`, "keyword.control.fret");
        excludeScope("code", `${name}()`, "storage.modifier.fret");
    }
});

test("layout heads, enum shorthand, handles and token paths use Route Omega spellings", () => {
    const layout = "support.class.layout.fret";
    for (const tag of ["row", "col", "flow", "grid", "stack", "frame"]) {
        expectScope("code", `  ${tag} &pane(w: 1fr) {`, layout, tag);
        expectScope("code", `${tag}: 0`, "entity.other.attribute-name.fret", tag);
    }
    for (const text of ["box {}", "spacer(1fr)", "row_name {}", "ui::row()", "let row = 0"]) {
        excludeScope("code", text, layout);
    }
    expectScope("code", ".Ready", "constant.other.enum.fret", "Ready");
    expectScope("code", "&panel_1", "variable.other.handle.fret", "&panel_1");
    for (const text of ["&if", "&bad__name", "& panel", "&&panel"]) {
        excludeScope("code", text, "variable.other.handle.fret");
    }
    const token = "variable.other.constant.token.fret";
    for (const root of ["view", "env", "palette", "StudioTokens", "pkg::StudioTokens", "pkg::ui::Tokens"]) {
        expectScope("code", `$${root}.space["2xs"].fill`, token, root);
    }
    expectScope("token-query", ".fill", token, "fill");
    expectScope("token-query", '["2xs"]', "meta.index.token-query.fret", "[");
    excludeScope("token-query", ".null", token);
    for (const text of ["$(theme.token)", "$ schema.token", "$if.token", "$pkg::true", "$Bad::Tokens.slot"]) {
        excludeScope("code", text, token);
    }
});

test("numbers, colors and operators follow the frozen maximal-munch spellings", () => {
    const units = ["px", "dp", "rem", "vw", "vh", "vmin", "vmax", "fr", "x", "ms", "s", "deg", "rad",
        "turn", "%", "u64"];
    for (const unit of units) {
        const magnitude = unit === "u64" ? "2_400" : "2_400.5";
        expectScope("code", magnitude + unit, "constant.numeric.fret", magnitude + unit);
        expectScope("code", magnitude + unit, "keyword.other.unit.fret", unit);
    }
    expectScope("code", "5%name", "keyword.other.unit.fret", "%");
    expectScope("code", "0.", "constant.numeric.fret", "0");
    for (const invalid of ["100sec", "1.5em", "1dp_extra", "1.5u64", "1e4", "1__0", "0xFF", ".5"]) {
        excludeScope("code", invalid, "constant.numeric.fret");
    }
    for (const color of ["#abc", "#CAFe", "#123ef0", "#000000aa"]) {
        expectScope("code", color, "constant.other.color.fret", color);
    }
    for (const invalid of ["#ab", "#abcde", "#1234567", "#123456789", "#ff00gg", "#abc_more"]) {
        excludeScope("code", invalid, "constant.other.color.fret");
    }
    for (const op of ["<=>", "<=>?", "?.", "??", "=>", "->", "::", "&&", "||", "==", "!=", "<=", ">="]) {
        expectScope("code", `${op} rhs`, "keyword.operator.fret", op);
    }
    expectScope("code", "...base", "keyword.operator.spread.fret", "...");
    excludeScope("code", "..=", "keyword.operator.fret");
});

test("comment and raw-string states preserve nesting and exact hash backreferences", () => {
    expectScope("code", "/// doc", "comment.line.documentation.fret", "///");
    expectScope("code", "// comment", "comment.line.double-slash.fret", "//");
    expectScope("code", "/* outer /* inner */ tail */", "comment.block.fret", "/*");
    const block = repository["block-comment"];
    assert.ok(block.patterns.some(({ include }) => include === "#block-comment"));
    assert.match("*/", new RegExp(block.end));

    const raw = repository["raw-string"];
    for (const count of [0, 1, 2, 24]) {
        const marks = "#".repeat(count);
        const opening = new RegExp(raw.begin).exec(`r${marks}"`);
        assert.equal(opening[1], marks);
        const end = endRegex(raw, opening);
        if (count) assert.doesNotMatch(`"${marks.slice(1)}`, end);
        assert.equal(end.exec(`"${marks}#tail`)[0], `"${marks}`);
    }
    expectScope("code", 'r##" /* raw */ "##', "string.quoted.other.raw.fret", 'r##"');
    excludeScope("code", 'var_r##"text"##', "string.quoted.other.raw.fret");
});

test("format strings use separate text, interpolation, delimiter and precision rules", () => {
    expectScope("code", 'f"text {value:.2}"', "string.quoted.double.format.fret", 'f"');
    expectScope("format-string", "{{", "constant.character.escape.brace.fret", "{{");
    expectScope("format-string", "}}", "constant.character.escape.brace.fret", "}}");
    expectScope("format-string", "}", "invalid.illegal.format-brace.fret", "}");
    expectScope("format-string", "{", "meta.embedded.interpolation.fret", "{");
    for (const precision of ["0", "01", "9", "10", "18"]) {
        expectScope("interpolation", `:.${precision}}`, "constant.numeric.precision.fret", `.${precision}`);
    }
    for (const text of [": .2}", ":.19}", ":.001}", ":.1_0}", ":.2 + 1}"]) {
        excludeScope("interpolation", text, "constant.numeric.precision.fret");
    }
    for (const group of ["parenthesized", "bracketed", "braced", "ternary", "type-arguments"]) {
        excludeScope(group, ":.2}", "constant.numeric.precision.fret");
    }
    for (const escape of [String.raw`\n`, String.raw`\"`, String.raw`\u{1F600}`, String.raw`\u{00000a}`]) {
        expectScope("cooked-string", escape, "constant.character.escape.fret", escape);
    }
    for (const escape of [String.raw`\q`, String.raw`\u{D800}`, String.raw`\u{110000}`]) {
        excludeScope("cooked-string", escape, "constant.character.escape.fret");
    }
    for (const control of ["\0", "\u0085", "\u061c", "\u202e", "\u200d", "\u2060", "\u2069", "\ufeff", "\r"]) {
        for (const context of ["code", "cooked-string", "raw-string", "format-string", "block-comment"]) {
            expectScope(context, control, "invalid.illegal.control-character.fret", control);
        }
    }
    excludeScope("code", "\r\n", "invalid.illegal.control-character.fret");
});

test("legacy CSS-like syntax gets no special scope", () => {
    for (const text of ["layer base {", "style (.foo) {", "template Panel {", "choreo fan(status) {",
        "forward root: Props<Layout>", "recover 0"]) {
        for (const scope of ["keyword.declaration.fret", "keyword.control.fret", "keyword.operator.fret"]) {
            excludeScope("code", text, scope);
        }
    }
    for (const key of ["radius-top-start: 8px", "bad__key: 1", "_ : 1"]) {
        excludeScope("code", key, "entity.other.attribute-name.fret");
    }
    expectScope("code", "radius_top_start: 8dp", "entity.other.attribute-name.fret", "radius_top_start");
    expectScope("code", "_0 <=>? value", "entity.other.attribute-name.fret", "_0");
});

test("language configuration indents code delimiters and preserves Fret words", () => {
    const config = require("./language-configuration.json");
    assert.deepEqual(config.comments, { lineComment: "//", blockComment: ["/*", "*/"] });
    assert.deepEqual(config.brackets, [["{", "}"], ["(", ")"], ["[", "]"]]);
    const increase = new RegExp(config.indentationRules.increaseIndentPattern);
    const decrease = new RegExp(config.indentationRules.decreaseIndentPattern);
    for (const line of ["row {", "  frame( // properties", "items: [", "frame { /* content */"]) {
        assert.match(line, increase);
    }
    for (const line of ["// row {", "/// text(", 'text("hi") // [', "/* block [", 'text("{")']) {
        assert.doesNotMatch(line, increase);
    }
    for (const line of ["\t}", "   ) @theme(apply: dusk)", "  ],"]) assert.match(line, decrease);
    assert.deepEqual("$st.pane_color -- _idx".match(new RegExp(config.wordPattern, "g")),
        ["st", "pane_color", "_idx"]);
});
