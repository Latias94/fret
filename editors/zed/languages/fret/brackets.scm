(_ "(" @open ")" @close)
(_ "[" @open "]" @close)
(_ "{" @open "}" @close)
(type_parameters "<" @open ">" @close)
(type_arguments "<" @open ">" @close)
(token_query "$(" @open ")" @close)

((format_string "f\"" @open "\"" @close)
 (#set! rainbow.exclude))
