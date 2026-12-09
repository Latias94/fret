(line_comment) @comment
(doc_comment) @comment.documentation
(block_comment) @comment

(revision_header) @keyword
(directive "@" @attribute name: _ @attribute)
(directive_attachment "@" @attribute name: _ @attribute)
(deprecation "@" @attribute "deprecated" @attribute)
(mod_override "@" @attribute "mod" @attribute)

[
  "import" "export" "package" "from" "as" "enum" "struct" "type" "const" "context" "fn"
  "extern" "readonly" "secret" "action" "state" "computed" "let" "tokens" "theme" "extends" "skin"
  "component" "wraps" "inout" "event" "out" "slot" "fill" "part" "override" "provide" "consume"
  "if" "else" "match" "for" "in" "key" "set" "emit" "write_intent" "on" "when" "using"
  "keyframes" "to" "choreography" "handoff" "cue" "at" "play" "transition" "keymap" "command_context" "mask"
] @keyword

["<=>" "<=>?" "=>" "->" "=" "?" "?." "..." "|"] @operator
(binary_expression operator: _ @operator)
(unary_expression operator: _ @operator)
["(" ")" "[" "]" "{" "}"] @punctuation.bracket
["," "." ";" ":" "::"] @punctuation.delimiter
(type_arguments "<" @punctuation.bracket ">" @punctuation.bracket)
(type_parameters "<" @punctuation.bracket ">" @punctuation.bracket)
(capabilities "<" @punctuation.bracket ">" @punctuation.bracket)

[(string) (raw_string) (format_text)] @string
(format_string "f\"" @string "\"" @string)
(escape_sequence) @string.escape
(interpolation "{" @punctuation.special "}" @punctuation.special)
[(number) (dimension) (percentage) (format_precision)] @number
(color) @constant
[(boolean) (null)] @constant.builtin
(slot_parameter "true" @constant.builtin)

((node tag: (path (identifier) @tag.builtin .))
 (#any-of? @tag.builtin "row" "col" "flow" "grid" "stack" "frame"))
(node tag: (path [(identifier) (type_identifier)] @tag .))
(node tag: (path [(identifier) (type_identifier)] @namespace "::"))

((named_type (name (type_identifier) @type.builtin .))
 (#eq? @type.builtin "Secret"))
(root_parameter name: _ @variable.parameter "Props" @type.builtin)
(part_capabilities "Skin" @type.builtin)
(named_type (name (identifier) @type .))
(discrete_type (name (identifier) @type .))
(enum_case name: _ @constant)
(dot_variant name: _ @constant)
(qualified_variant (type_identifier) @constant .)
(variant_pattern name: (identifier) @constant)
(commit_trigger ["change" "blur" "enter"] @constant)

(function_declaration name: _ @function)
(call_expression function: (path [(identifier) (type_identifier)] @function.call .))
(call_expression function: (path [(identifier) (type_identifier)] @function.call . (type_arguments) .))
(action_declaration name: _ @function)
(emit_statement target: (name [(identifier) (type_identifier)] @function.call .))
(on_handler event: _ @function)
(event_declaration name: _ @function)
(const_declaration name: _ @constant)

(handle "&" @punctuation.special name: _ @variable.special)
(token_query "$" @punctuation.special)
(token_path namespace: _ @namespace)
(token_path schema: _ @constant)
(token_path key: (identifier) @constant)
(import_declaration alias: _ @namespace)
(import_item alias: (identifier) @namespace)
(tokens_declaration alias: _ @namespace)

(property name: _ @property)
(named_actual name: _ @property)
(named_argument name: _ @property)
(struct_field name: _ @property)
(payload_field name: _ @property)
(record_field name: _ @property)
(token_group name: (identifier) @property)
(token_field name: (identifier) @property)
(theme_group name: (identifier) @property)
(theme_field name: (identifier) @property)
(track_field name: _ @property)
(virtual_option name: _ @property)
(deprecated_field name: _ @property)
(field_expression name: _ @property)
(place_field name: _ @property)
(slot_parameter name: _ @property)
(part_skin name: _ @property)
(mod_part name: _ @property)
(part_attachment name: _ @property)
(part_attachment forward: _ @property)
(override_part name: _ @property)
(export_part name: _ @property)
(export_part forward: _ @property)
(event_binding key: _ @property)
(fill_argument key: _ @property)
(named_pattern name: _ @property)

(function_parameter name: (identifier) @variable.parameter)
(component_parameter name: (identifier) @variable.parameter)
(skin_parameter name: (identifier) @variable.parameter)
(event_binding name: (identifier) @variable.parameter)
(fill_argument name: (identifier) @variable.parameter)
(discard) @variable.builtin
(type_identifier) @type
(identifier) @variable
