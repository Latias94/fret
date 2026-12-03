(node_children "{" @open "}" @close)
(type "(" @open ")" @close)

((string "\"" @open "\"" @close)
  (#set! rainbow.exclude))
