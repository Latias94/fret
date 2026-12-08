(line_comment) @comment
(doc_comment) @comment.documentation
(block_comment) @comment

(revision_header) @keyword
[
  "export" "package" "import" "as" "from"
  "enum" "struct" "type" "const" "context" "fn" "template" "theme"
  "param" "event" "forward" "Props" "out" "extern" "action" "state" "computed" "let"
  "layer" "style" "keymap" "keyframes" "choreography" "slot" "provide" "consume"
  "command-context" "root"
] @keyword
["if" "else" "match" "for" "in" "key" "on" "set" "emit" "mask" "override"] @keyword
["to" "handoff" "cue" "at" "play" "transition" "duration" "curve" "phase"] @keyword
["enter" "exit" "change" "blur" "overlap" "wait-exit"] @constant.builtin
["inout" "readonly" "secret" "using"] @keyword
(layer_name) @constant.builtin

["<=>" "<=>?" "=>" "->" "="] @operator
(binary_expression operator: _ @operator)
(unary_expression operator: _ @operator)
["?" "|" "..."] @operator
["(" ")" "[" "]" "{" "}"] @punctuation.bracket
["," "." ";" ":" "::"] @punctuation.delimiter
(type_arguments "<" @punctuation.bracket ">" @punctuation.bracket)
(type_parameters "<" @punctuation.bracket ">" @punctuation.bracket)

[(string) (raw_string) (format_text)] @string
(format_string "f\"" @string "\"" @string)
(escape_sequence) @string.escape
(interpolation "{" @punctuation.special "}" @punctuation.special)
(format_precision) @number
[(number) (dimension)] @number
(color) @constant
[(boolean) (null) (auto)] @constant.builtin

(type_identifier) @type
(enum_case name: _ @constant)
(variant_pattern name: _ @constant)
(named_type (identifier) @type)
(function_declaration name: _ @function)
(call_expression function: _ @function.call)
(action_declaration name: _ @function)
(emit_statement target: [(identifier) (qualified_name)] @function.call)

(node tag: [(identifier) (type_identifier)] @tag)
(node tag: (qualified_name (identifier) @namespace))
(node tag: (qualified_name [(identifier) (type_identifier)] @tag .))
(selector_path target: _ @tag)
[(class_selector) (state_selector)] @attribute
(predicate_function [":is" ":not"] @attribute)
(attribute_selector name: _ @property)
(attribute_selector value: (type_identifier) @constant)
(part_selector name: _ @property)
(export_part name: _ @property)
(export_part forward: _ @property)

["@tokens" "@style-facts" "@focus" "@part" "@deprecated"] @attribute
(directive "@" @attribute name: _ @attribute)
(directive_attachment "@" @attribute name: _ @attribute)
(reference "&" @punctuation.special name: _ @variable.special)
(token_query "$(" @punctuation.special ")" @punctuation.special)
(token_path (key) @constant)
(namespaced_token_path namespace: _ @namespace)
(import_declaration alias: _ @namespace)
(import_item alias: (identifier) @namespace)

(property name: _ @property)
(named_actual name: _ @property)
(named_argument name: _ @property)
(struct_field name: _ @property)
(payload_field name: _ @property)
(record_field name: _ @property)
(field_expression name: _ @property)
(writable member: _ @property)
(context_entry name: _ @property)
(style_fact name: _ @property)
(on_handler event: _ @function)
(event_declaration name: _ @function)
(param_declaration name: _ @variable.parameter)
(function_parameter name: [(identifier) (local_identifier)] @variable.parameter)
(event_binding name: [(identifier) (local_identifier)] @variable.parameter)

(identifier) @variable
(local_identifier) @variable
(discard) @comment
