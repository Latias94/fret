; Query the pinned KDL v2 tree. Fret node names and property keys occupy
; different fields, even when they share a spelling (for example, layer).

(string) @string
[(escape) (escaped_whitespace)] @string.escape
(number) @number
["#true" "#false"] @boolean
"#null" @constant.builtin
(type name: (identifier) @type)

["{" "}" "(" ")"] @punctuation.bracket
";" @punctuation.delimiter
"=" @operator

(node name: (identifier) @label)
(prop key: (identifier) @property)

((node name: (identifier) @keyword)
  (#any-of? @keyword
    "action" "animation" "at" "bind" "computed" "consume" "cue" "emit" "exit" "export"
    "extern" "import" "key-context" "keyframes" "keymap" "layer" "layout-transition" "on"
    "param" "provide" "set" "slot" "spring" "state" "style" "template" "theme" "tokens"
    "transition"))

((node name: (identifier) @keyword)
  (#any-of? @keyword "if" "else-if" "else" "for" "use"))

((node name: (identifier) @tag)
  (#any-of? @tag
    "accordion" "alert_dialog" "autocomplete" "box" "button" "checkbox" "checkbox_group"
    "collapsible" "combobox" "command_palette" "context_menu" "custom" "data_grid"
    "data_table" "dialog" "drag_number" "drawer" "field" "fieldset" "form"
    "hold_button" "host_slot" "hover_card" "icon" "listbox" "menu" "menu_bar" "menu_item"
    "menu_item_checkbox" "menu_item_radio" "meter" "nine_slice" "popover"
    "radial_menu" "radio_group" "render-slot" "scroll-view" "scroll_area" "scroll_bar"
    "scroll_view" "select" "sheet" "slider" "split_pane" "sprite" "switch" "tabs" "text"
    "text-area" "text-input" "text_area" "text_input" "toast_viewport" "toggle"
    "toggle_group" "toolbar" "tooltip" "tree_view" "viewport"))

((node
   name: (identifier) @_export
   . (node_field argument: (value (string) @keyword)))
  (#eq? @_export "export")
  (#any-of? @keyword "style" "template"))

((node
   name: (identifier) @_declaration
   . (node_field argument: (value (string) @_typed_name))
   . [(node_field property: (prop key: (identifier) @type))
      (node_field argument: (value (string) @type))])
  (#any-of? @_declaration "state" "param")
  (#match? @_typed_name ":$"))

((node_field argument: (value (string) @keyword))
  (#eq? @keyword "...rest"))

((prop key: (identifier) @keyword)
  (#any-of? @keyword "in" "merge-props"))

((prop key: (identifier) @attribute)
  (#match? @attribute "^(part$|id$|class$|role$|aria-|data-|bind:|class:|on-|cue-|context-slot:|material-param[.]|field:)"))

((node name: (identifier) @attribute)
  (#match? @attribute "^(on-|cue-|material-param[.])"))

((value (string) @constant)
  (#match? @constant "^[$][[:alnum:]_]+((::|[.-])[[:alnum:]_]+)*$"))

; KDL exposes string fragments, so capture the fragment containing an unescaped
; opening brace. Escaped brace pairs at the front do not count as interpolation.
((string_fragment) @string.special
  (#match? @string.special "^(?:[^{]|[{][{])*[{][^{]"))

[(single_line_comment) (multi_line_comment) (version)] @comment
[(node_comment) (node (node_comment))] @comment
[(node_field_comment) (node_children_comment)] @comment
