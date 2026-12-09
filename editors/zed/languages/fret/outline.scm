(doc_comment) @annotation

(import_declaration "import" @context path: _ @name) @item
(reexport_declaration (visibility) @context "from" @context path: _ @name) @item
(enum_declaration "enum" @context name: _ @name) @item
(enum_case name: _ @name) @item
(struct_declaration "struct" @context name: _ @name) @item
(type_declaration "type" @context name: _ @name) @item
(function_declaration "fn" @context name: _ @name) @item
(const_declaration "const" @context name: _ @name) @item
(let_declaration "let" @context pattern: _ @name) @item
(context_declaration "context" @context name: _ @name) @item
(extern_declaration "extern" @context name: _ @name) @item
(action_declaration "action" @context name: _ @name) @item
(tokens_declaration "tokens" @context name: _ @name) @item
(theme_declaration "theme" @context name: _ @name) @item
(skin_declaration "skin" @context name: _ @name) @item
(part_skin "part" @context name: _ @name) @item
(mod_override "@" @context "mod" @context "override" @context target: _ @name) @item
(mod_part "part" @context name: _ @name) @item
(keyframes_declaration "keyframes" @context name: _ @name) @item
(keymap_declaration "keymap" @context name: _ @name) @item
(keymap_declaration !name "keymap" @name) @item
(choreography "choreography" @context name: _ @name) @item
(component_declaration "component" @context name: _ @name) @item
(event_declaration "event" @context name: _ @name) @item
(state_declaration "state" @context name: _ @name) @item
(computed_declaration "computed" @context name: _ @name) @item
(out_declaration "out" @context name: _ @name) @item
(slot "slot" @context name: _ @name) @item
(slot !name "slot" @name) @item
(part_attachment "export" @context "part" @context name: _ @name) @item
(export_part "export" @context "part" @context name: _ @name) @item
(override_part "override" @context "part" @context name: _ @name) @item
