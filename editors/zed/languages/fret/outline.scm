(doc_comment) @annotation

(template_declaration "template" @context name: _ @name) @item
(enum_declaration "enum" @context name: _ @name) @item
(enum_case name: _ @name) @item
(struct_declaration "struct" @context name: _ @name) @item
(type_declaration "type" @context name: _ @name) @item
(function_declaration "fn" @context name: _ @name) @item
(const_declaration "const" @context name: _ @name) @item
(alias_declaration "let" @context name: _ @name) @item
(context_declaration "context" @context name: _ @name) @item
(extern_declaration "extern" @context name: _ @name) @item
(action_declaration "action" @context name: _ @name) @item
(theme_declaration "theme" @context name: _ @name) @item
(style_sheet "style" @context (selectors) @name) @item
(keyframes_declaration "keyframes" @context name: _ @name) @item
(keymap_declaration "keymap" @context name: _ @name) @item
(choreography "choreography" @context name: _ @name) @item
(param_declaration "param" @context name: _ @name) @item
(event_declaration "event" @context name: _ @name) @item
(state_declaration "state" @context name: _ @name) @item
(computed_declaration "computed" @context name: _ @name) @item
(out_declaration "out" @context name: _ @name) @item
(slot "slot" @context name: _ @name) @item
