(_ "(" @open ")" @close)
(_ "[" @open "]" @close)
(_ "{" @open "}" @close)
(type_parameters "<" @open ">" @close)
(type_arguments "<" @open ">" @close)
(capabilities "<" @open ">" @close)

((format_string "f\"" @open "\"" @close)
 (#set! rainbow.exclude))
