const DIGITS = '[0-9](?:_?[0-9])*';
const NUMBER = `${DIGITS}(?:\\.${DIGITS})?(?:[eE][+-]?${DIGITS})?`;
const UNIT = '(?:px|rem|vw|vh|vmin|vmax|%|fr|ms|s|deg|rad|turn|x)';
const KEY = '[a-z][a-z0-9]*(?:-[a-z0-9]+)*';
const NODE_HEADS = [
  'if', 'else', 'for', 'match', 'let', 'slot', 'on', 'style', 'provide', 'consume',
  'param', 'event', 'forward', 'out', 'state', 'computed', 'choreography',
  'import', 'theme', 'extern', 'action', 'export',
];
const RESERVED_VALUES = ['true', 'false', 'null', 'match', 'auto', 'let'];
const CONTEXTUAL_NAMES = [...new Set([...NODE_HEADS, ...RESERVED_VALUES, 'root', 'mask', 'emit', 'override'])];
const BINDABLE_CONTEXT_NAMES = CONTEXTUAL_NAMES.filter((name) => !RESERVED_VALUES.includes(name));

const list = (item) => seq(item, repeat(seq(',', item)), optional(','));
const line = ($) => choice($._newline, alias($._comment_newline, $.block_comment));
const lines = ($) => repeat(line($));
const continuation = ($, item) => seq(lines($), item);
const end = ($) => choice(';', line($), $._implicit_end);
const done = (rule) => seq(rule, optional(';'));
const parens = ($, item) => seq(alias($._paren_open, '('), item, alias($._paren_close, ')'));
const brackets = ($, item) => seq(alias($._bracket_open, '['), item, alias($._bracket_close, ']'));
const angles = ($, item) => seq(alias($._angle_open, '<'), item, alias($._angle_close, '>'));
const braces = ($, open, item) => seq(alias(open, '{'), item, alias($._brace_close, '}'));
const softBraces = ($, item) => braces($, $._soft_brace_open, item);
const block = ($, ...items) => braces($, $._block_open, repeat(choice(line($), ...items)));
const typedName = ($, name) => seq(field('name', name), ':', field('type', continuation($, $.type)));
const initializer = ($) => seq('=', field('value', continuation($, $._expression)));
const declaration = ($, keyword, ...parts) => seq(optional($.visibility), keyword, ...parts);
const attachments = ($) => repeat($.directive_attachment);
const valueBody = ($) => choice(seq(initializer($), end($)), done($.pure_block));
const letBinding = ($, name) => seq(
  'let', field('name', name), optional(seq(':', field('type', continuation($, $.type)))),
  initializer($), end($),
);

const binary = ($, left, operator, right = left) => seq(
  field('left', left), field('operator', operator), field('right', continuation($, right)),
);

module.exports = grammar({
  name: 'fret',

  word: ($) => $._word,

  reserved: {
    global: () => [],
    bindable: () => RESERVED_VALUES,
    node: () => NODE_HEADS,
  },

  extras: ($) => [/[ \t]/, $._soft_newline, $.line_comment, $.doc_comment, $.block_comment],

  externals: ($) => [
    $._newline, $._soft_newline, $._implicit_end, $.block_comment, $._comment_newline,
    $._selector_end, $._arm_start, $._arm_arrow,
    $.raw_string, $._paren_open, $._paren_close, $._bracket_open, $._bracket_close,
    $._block_open, $._root_block_open, $._soft_brace_open, $._brace_close, $._angle_open, $._angle_close,
    $._query_open, $._format_open, $.format_text, $._escaped_brace, $._format_close,
    $._interpolation_open, $._interpolation_close, $._recovery,
  ],

  // A hard line after an if block can start its else tail or the next item.
  conflicts: ($) => [[$.if_node], [$.if_handler]],

  rules: {
    source_file: ($) => seq(
      optional('\uFEFF'), lines($), $.revision_header, choice(line($), $._implicit_end),
      repeat(choice(line($), $._top_item)),
    ),
    revision_header: () => '@fret(1)',

    _top_item: ($) => choice(
      $.import_declaration, $.enum_declaration, $.struct_declaration, $.type_declaration,
      $.template_declaration, $.theme_declaration, $.style_sheet, $.keyframes_declaration,
      $.const_declaration, $.context_declaration, $.function_declaration, $.alias_declaration,
      $.layer_block, $.extern_declaration, $.action_declaration, $.state_declaration,
      $.computed_declaration, $.keymap_declaration, $._standalone_directive,
    ),
    visibility: ($) => seq('export', optional(parens($, 'package'))),
    import_declaration: ($) => declaration($, 'import', choice(
      seq(field('path', $._string), optional(seq('as', field('alias', $._bindable)))),
      seq($.import_list, 'from', field('path', $._string)),
    ), end($)),
    import_list: ($) => softBraces($, list($.import_item)),
    import_item: ($) => choice(
      seq(field('name', $.type_identifier), optional(seq('as', field('alias', $.type_identifier)))),
      seq(field('name', $._bindable), optional(seq('as', field('alias', $._bindable)))),
    ),
    enum_declaration: ($) => declaration(
      $, 'enum', field('name', $.type_identifier), optional($.type_parameters), attachments($),
      done(softBraces($, list($.enum_case))),
    ),
    enum_case: ($) => seq(field('name', $.type_identifier), optional($.payload), attachments($)),
    struct_declaration: ($) => declaration(
      $, 'struct', field('name', $.type_identifier), optional($.type_parameters), attachments($),
      done($.struct_block),
    ),
    struct_block: ($) => block($, $.struct_field),
    struct_field: ($) => seq(typedName($, $._value_name), optional(initializer($)), attachments($), choice(',', end($))),
    type_declaration: ($) => declaration(
      $, 'type', field('name', $.type_identifier), optional($.type_parameters),
      '=', field('type', continuation($, $.type)), attachments($), end($),
    ),
    type: ($) => seq(choice($.named_type, $.string_type), optional('?')),
    named_type: ($) => seq($._name, optional($.type_arguments)),
    string_type: ($) => seq($._string, repeat(seq('|', continuation($, $._string)))),
    type_parameters: ($) => angles($, list(field('name', $.type_identifier))),
    type_arguments: ($) => angles($, list($.type)),
    const_declaration: ($) => declaration(
      $, 'const', typedName($, $._bindable), initializer($), attachments($), end($),
    ),
    context_declaration: ($) => declaration(
      $, 'context', typedName($, $._bindable), optional(initializer($)), attachments($), end($),
    ),
    function_declaration: ($) => declaration(
      $, 'fn', field('name', $._bindable), optional($.type_parameters), $.function_parameters,
      '->', field('type', continuation($, $.type)), attachments($), valueBody($),
    ),
    function_parameters: ($) => parens($, optional(list($.function_parameter))),
    function_parameter: ($) => typedName($, $._local_binding),
    template_declaration: ($) => declaration(
      $, 'template', field('name', $.type_identifier), optional($.type_parameters),
      attachments($), done($.template_block),
    ),
    template_block: ($) => block(
      $, $.param_declaration, $.event_declaration, $.forward_declaration, $.out_declaration,
      $.state_declaration, $.computed_declaration, $.choreography, $._body_item,
    ),
    param_declaration: ($) => seq(
      'param', optional($.port_mode), typedName($, $._bindable),
      optional(initializer($)), attachments($), end($),
    ),
    port_mode: () => seq('inout', optional('!')),
    event_declaration: ($) => seq('event', field('name', $._bindable), $.signature, attachments($), end($)),
    forward_declaration: ($) => seq('forward', 'root', ':', 'Props', angles($, list($.type_identifier)), end($)),
    extern_declaration: ($) => seq(
      'extern', optional('readonly'), optional('secret'), typedName($, $._bindable),
      optional(seq('=', field('host', continuation($, $._string)))), attachments($), end($),
    ),
    action_declaration: ($) => seq(
      'action', field('name', $._bindable), $.signature,
      optional(seq('=', field('host', continuation($, $._string)))), attachments($), end($),
    ),
    signature: ($) => parens($, optional($._payload_type)),
    payload: ($) => parens($, $._payload_type),
    _payload_type: ($) => choice($.type, list($.payload_field)),
    payload_field: ($) => typedName($, $._value_name),
    state_declaration: ($) => seq('state', typedName($, $._bindable), initializer($), attachments($), end($)),
    computed_declaration: ($) => seq('computed', typedName($, $._bindable), valueBody($)),
    out_declaration: ($) => seq('out', typedName($, $._bindable), valueBody($)),
    alias_declaration: ($) => letBinding($, $._bindable),
    let_declaration: ($) => letBinding($, $._local_binding),
    pure_block: ($) => braces($, $._block_open, seq(
      repeat(choice(line($), $.let_declaration)), field('result', $._expression), lines($),
    )),

    theme_declaration: ($) => declaration(
      $, 'theme', field('name', $._bindable), attachments($), done($.theme_block),
    ),
    theme_block: ($) => block($, $.import_declaration, $.style_sheet, $.layer_block, $._standalone_directive),
    layer_block: ($) => seq('layer', $.layer_name, done(block($, $.style_sheet))),
    layer_name: () => choice('reset', 'base', 'components', 'overrides'),
    style_sheet: ($) => declaration(
      $, 'style', optional(seq('layer', $.layer_name)), $.selectors, attachments($), done($.style_block),
    ),
    inline_style: ($) => seq(
      'style', optional(seq('layer', $.layer_name)), optional($.selectors), attachments($), done($.style_block),
    ),
    style_block: ($) => block($, $.property, $.alias_declaration, $.nested_style, $._standalone_directive),
    nested_style: ($) => seq($.predicate_run, optional($._selector_end), done($.style_block)),
    selectors: ($) => parens($, list($.selector)),
    selector: ($) => seq(
      choice(
        seq(choice(
          $.selector_path,
          seq(field('target', $.reference), optional($.part_selector)),
          $.part_selector,
        ), optional($.predicate_run)),
        $.predicate_run,
      ),
      optional($._selector_end),
    ),
    selector_path: ($) => seq(
      field('target', $._name_segment), optional(choice($.part_selector, seq('::', $.selector_path))),
    ),
    part_selector: ($) => seq('::', 'part', parens($, field('name', $._key))),
    predicate_run: ($) => repeat1(choice($._flat_predicate, $.predicate_function)),
    _flat_predicate: ($) => choice($.class_selector, $.attribute_selector, $.state_selector),
    class_selector: () => token(new RegExp(`\\.${KEY}`)),
    state_selector: () => choice(token(new RegExp(`:${KEY}`)), ':is', ':not'),
    attribute_selector: ($) => brackets($, seq(
      field('name', $._key),
      optional(seq('=', field('value', choice($._scalar, $.identifier, $.type_identifier, $.negative_literal)))),
    )),
    predicate_function: ($) => seq(choice(':is', ':not'), parens($, list($.flat_selector))),
    flat_selector: ($) => seq(repeat1($._flat_predicate), optional($._selector_end)),

    keymap_declaration: ($) => seq('keymap', optional(field('name', $.type_identifier)), attachments($), done($.keymap_block)),
    keymap_block: ($) => block($, $.directive),
    keyframes_declaration: ($) => declaration(
      $, 'keyframes', field('name', $._bindable), attachments($), done($.keyframes_block),
    ),
    keyframes_block: ($) => block($, $.keyframe),
    keyframe: ($) => seq(choice('from', 'to', $.dimension), done($.frame_block)),
    frame_block: ($) => block($, $.property, seq($.emit_statement, end($)), $._standalone_directive),
    choreography: ($) => seq('choreography', field('name', $._bindable), $.condition, done($.choreography_block)),
    choreography_block: ($) => block($, $.edge),
    edge: ($) => seq('from', $.edge_states, '->', continuation($, $.edge_states), done($.edge_block)),
    edge_states: ($) => choice('*', seq($._name, repeat(seq('|', continuation($, $._name))))),
    edge_block: ($) => block($, $.handoff, $.motion_cue, $.motion_target),
    handoff: ($) => seq('handoff', ':', choice('wait-exit', seq('overlap', $.condition)), end($)),
    motion_cue: ($) => seq('cue', $.arguments, 'at', field('offset', $._expression), end($)),
    motion_target: ($) => seq($.reference, done($.track_block)),
    track_block: ($) => block($, $.track),
    track: ($) => seq(
      choice(seq('play', field('name', $._name)), seq('transition', field('name', $._key))),
      repeat($.track_field), optional(seq('at', field('offset', $._expression))), end($),
    ),
    track_field: ($) => choice(
      seq(choice('duration', 'curve'), ':', field('value', continuation($, $._expression))),
      seq('phase', ':', continuation($, choice('enter', 'exit'))),
    ),

    _body_item: ($) => choice(
      $.node, $.property, $.let_declaration, $.if_node, $.match_node, $.for_node,
      $.slot, $.provide_statement, $.consume_statement, $.inline_style, $.on_handler,
      $._standalone_directive,
    ),
    body_block: ($) => block($, $._body_item),
    node_block: ($) => block($, $._body_item, $.root_block, $.command_context, seq($._self_modifier, end($))),
    root_block: ($) => seq('root', done(braces($, $._root_block_open, repeat(choice(line($), $.property))))),
    node: ($) => seq(
      field('tag', choice(
        alias(choice(reserved('node', $._word), $._snake_word, 'root', 'mask', 'emit', 'override'), $.identifier),
        $.type_identifier, $.qualified_name, $.specialized_name,
      )),
      optional(field('handle', $.reference)), optional($.actuals),
      repeat(choice($.directive_attachment, $._self_modifier)), choice(done($.node_block), end($)),
    ),
    _self_modifier: ($) => choice($.export_part, $.root_spread),
    root_spread: () => seq('...', 'root'),
    export_part: ($) => seq(
      'export', '@part', parens($, seq(
        field('name', $._key), optional(seq('=', field('forward', $._key))),
        optional(seq(',', optional(seq('styles', ':', brackets($, list($._key)), optional(','))))),
      )), repeat($.deprecation),
    ),
    deprecation: ($) => seq('@deprecated', $.directive_arguments),
    actuals: ($) => parens($, optional(list(choice($.named_actual, $._expression)))),
    named_actual: ($) => seq(field('name', $._value_name), $._binding),
    property: ($) => seq(field('name', $._key), $._binding, end($)),
    _binding: ($) => choice(
      seq(':', field('value', continuation($, $._expression))),
      seq('<=>', field('value', continuation($, $.writable)), optional($.commit_policy)),
      seq('<=>?', field('value', continuation($, $._expression)), optional($.commit_policy)),
    ),
    commit_policy: () => seq('using', choice('change', 'blur', 'enter')),
    writable: ($) => seq(field('name', $.identifier), repeat(choice(
      seq('.', field('member', $.identifier)), brackets($, alias(token(new RegExp(DIGITS)), $.number)),
    ))),
    condition: ($) => parens($, $._expression),
    if_node: ($) => seq(
      'if', $.condition, attachments($), $.body_block, optional(choice(';', $.else_node)),
    ),
    else_node: ($) => seq(lines($), 'else', choice($.if_node, seq(attachments($), done($.body_block)))),
    match_node: ($) => seq('match', $.scrutinees, attachments($), done($.node_arm_block)),
    node_arm_block: ($) => block($, $.node_arm),
    node_arm: ($) => seq($._arm_start, $._arm_pattern, alias($._arm_arrow, '=>'), lines($), attachments($), done($.body_block)),
    for_node: ($) => seq(
      'for', field('item', $._local_binding), optional(seq(',', field('index', $._local_binding))),
      optional(seq('in', field('source', $.condition), 'key', field('key', $.condition))),
      attachments($), done($.body_block),
    ),
    slot: ($) => seq(
      'slot', field('name', $._key), optional(parens($, optional(list($.slot_argument)))),
      attachments($), choice(done($.body_block), end($)),
    ),
    slot_argument: ($) => seq(field('name', $._bindable), optional(seq(':', field('value', continuation($, $._expression))))),
    provide_statement: ($) => seq('provide', $._name, choice(
      seq(':', field('value', continuation($, $._expression))),
      seq('<=>', field('value', continuation($, $.writable))),
    ), end($)),
    consume_statement: ($) => seq(
      'consume', optional($.port_mode), field('context', $._name), 'as', field('name', $._bindable),
      optional(seq(':', field('type', continuation($, $.type)))), optional(initializer($)), end($),
    ),
    command_context: ($) => seq('command-context', done(block($, $.context_entry, $.context_mask))),
    context_entry: ($) => seq(field('name', $._key), ':', field('value', continuation($, $._expression)), end($)),
    context_mask: ($) => seq('mask', field('name', $._key), end($)),
    on_handler: ($) => seq(
      'on', field('event', $.identifier), optional(parens($, list($.event_binding))),
      '=>', continuation($, $._handler_body),
    ),
    event_binding: ($) => choice(
      seq(field('field', $._value_name), ':', field('name', $._local_binding)),
      field('name', choice($._bindable, $.discard)),
    ),
    _handler_body: ($) => choice(done($.handler_block), seq($._operation, end($))),
    handler_block: ($) => block($, $.let_declaration, seq($._operation, end($)), $.if_handler, $.match_handler),
    if_handler: ($) => seq('if', $.condition, $.handler_block, optional(choice(';', $.else_handler))),
    else_handler: ($) => seq(lines($), 'else', choice($.if_handler, done($.handler_block))),
    match_handler: ($) => seq('match', $.scrutinees, done(block($, $.handler_arm))),
    handler_arm: ($) => seq($._arm_start, $._arm_pattern, alias($._arm_arrow, '=>'), continuation($, $._handler_body)),
    _operation: ($) => choice($.emit_statement, $.set_statement),
    emit_statement: ($) => seq('emit', field('target', choice($._name, $.condition)), $.arguments),
    set_statement: ($) => seq('set', field('target', $.writable), initializer($)),

    scrutinees: ($) => parens($, list($._expression)),
    match_expression: ($) => seq('match', $.scrutinees, softBraces($, list($.value_arm))),
    value_arm: ($) => seq($._arm_pattern, '=>', field('value', $._expression)),
    _arm_pattern: ($) => choice($.pattern, $.tuple_patterns),
    tuple_pattern: ($) => parens($, list($.pattern)),
    tuple_patterns: ($) => seq($.tuple_pattern, repeat(seq('|', $.tuple_pattern))),
    pattern: ($) => seq($._case_pattern, repeat(seq('|', $._case_pattern))),
    _case_pattern: ($) => choice($.binding_pattern, $.discard, $._scalar, $.negative_literal, $.variant_pattern),
    binding_pattern: ($) => field('name', choice($._bindable, $.local_identifier)),
    negative_literal: ($) => seq('-', choice($.number, $.dimension)),
    variant_pattern: ($) => seq(
      field('name', choice($.type_identifier, $.qualified_name)),
      optional(parens($, choice(
        seq($.rest_pattern, optional(',')),
        seq($._pattern_argument, repeat(seq(',', $._pattern_argument)), optional(seq(',', optional(seq($.rest_pattern, optional(',')))))),
      ))),
    ),
    _pattern_argument: ($) => choice($.named_pattern, $.pattern),
    named_pattern: ($) => seq(field('name', $._value_name), ':', field('pattern', $.pattern)),
    rest_pattern: () => '...',

    _expression: ($) => choice($._recover, $.conditional_expression),
    conditional_expression: ($) => seq(
      field('condition', $._recover), '?', field('consequence', continuation($, $._expression)),
      ':', field('alternative', continuation($, $._expression)),
    ),
    _recover: ($) => choice($._coalesce, alias($._recover_binary, $.binary_expression)),
    _recover_binary: ($) => binary($, $._coalesce, 'recover', $._recover),
    _coalesce: ($) => choice($._or, alias($._coalesce_binary, $.binary_expression)),
    _coalesce_binary: ($) => binary($, $._or, '??', $._coalesce),
    _or: ($) => choice($._and, alias($._or_binary, $.binary_expression)),
    _or_binary: ($) => binary($, $._or, '||', $._and),
    _and: ($) => choice($._equality, alias($._and_binary, $.binary_expression)),
    _and_binary: ($) => binary($, $._and, '&&', $._equality),
    _equality: ($) => choice($._comparison, alias($._equality_binary, $.binary_expression)),
    _equality_binary: ($) => binary($, $._comparison, choice('==', '!=')),
    _comparison: ($) => choice($._sum, alias($._comparison_binary, $.binary_expression)),
    _comparison_binary: ($) => binary($, $._sum, choice('<', '<=', '>', '>=')),
    _sum: ($) => choice($._product, alias($._sum_binary, $.binary_expression)),
    _sum_binary: ($) => binary($, $._sum, choice('+', '-'), $._product),
    _product: ($) => choice($._unary, alias($._product_binary, $.binary_expression)),
    _product_binary: ($) => binary($, $._product, choice('*', '/', '%'), $._unary),
    _unary: ($) => choice($._postfix, $.unary_expression),
    unary_expression: ($) => seq(field('operator', choice('!', '-')), field('operand', $._unary)),
    _postfix: ($) => choice($._primary, $.field_expression, $.index_expression),
    field_expression: ($) => seq(field('object', $._postfix), '.', field('name', $.identifier)),
    index_expression: ($) => seq(field('object', $._postfix), brackets($, field('index', $._expression))),
    _primary: ($) => choice(
      $._scalar, $.format_string, $.token_query, $.reference, $.match_expression,
      $.path_expression, $.call_expression, $.local_identifier, $.parenthesized_expression,
      $.list_expression, $.record_expression,
    ),
    path_expression: ($) => $._path_ref,
    call_expression: ($) => seq(field('function', $._path_ref), $.arguments),
    parenthesized_expression: ($) => parens($, $._expression),
    arguments: ($) => parens($, optional(list(choice($.named_argument, $._expression)))),
    named_argument: ($) => seq(field('name', $._value_name), ':', field('value', $._expression)),
    list_expression: ($) => brackets($, optional(list(choice($.spread, $._expression)))),
    record_expression: ($) => softBraces($, optional(list(choice($.spread, $.record_field, $.shorthand_field)))),
    record_field: ($) => seq(field('name', $._value_name), ':', field('value', $._expression)),
    shorthand_field: ($) => $._bindable,
    spread: ($) => seq('...', $._expression),
    _scalar: ($) => choice($.number, $.dimension, $.color, $._string, $.boolean, $.null, $.auto),
    boolean: () => choice('true', 'false'),
    null: () => 'null',
    auto: () => 'auto',
    number: () => token(new RegExp(NUMBER)),
    dimension: () => token(new RegExp(`${NUMBER}${UNIT}|${DIGITS}u64`)),
    color: () => /#(?:[0-9A-Fa-f]{3}|[0-9A-Fa-f]{4}|[0-9A-Fa-f]{6}|[0-9A-Fa-f]{8})/,
    _string: ($) => choice($.string, $.raw_string),
    string: () => /"(?:[^"\\\r\n]|\\(?:["\\nrt]|u\{[0-9A-Fa-f]{1,6}\}))*"/,
    format_string: ($) => seq(
      alias($._format_open, 'f"'), repeat(choice(
        $.format_text, $.escape_sequence, alias($._escaped_brace, $.escape_sequence), $.interpolation,
      )), alias($._format_close, '"'),
    ),
    escape_sequence: () => token.immediate(/\\(?:["\\nrt]|u\{[0-9A-Fa-f]{1,6}\})/),
    interpolation: ($) => seq(
      alias($._interpolation_open, '{'), $._expression, optional(seq(':', $.format_precision)),
      alias($._interpolation_close, '}'),
    ),
    format_precision: () => /\.(?:0?[0-9]|1[0-8])/,
    token_query: ($) => seq(
      alias($._query_open, '$('), $._qualified_token_path, alias($._paren_close, ')'),
    ),
    _qualified_token_path: ($) => choice($.token_path, $.namespaced_token_path),
    namespaced_token_path: ($) => seq(field('namespace', $.identifier), '::', $._qualified_token_path),
    token_path: ($) => seq($._key, repeat(choice(seq('.', $._key), brackets($, $._string)))),

    _standalone_directive: ($) => choice($.directive, $.tokens_directive, $.style_facts_directive, $.focus_directive),
    directive: ($) => seq('@', field('name', $._key), optional($.directive_arguments),
      choice(done($.directive_block), end($))),
    directive_attachment: ($) => seq('@', field('name', $._key), optional($.directive_arguments)),
    directive_arguments: ($) => parens($, repeat1($._directive_tree)),
    directive_block: ($) => softBraces($, repeat($._directive_tree)),
    _directive_tree: ($) => choice(
      $._scalar, $.format_string, $.identifier, $.type_identifier, $.local_identifier,
      $.kebab_key, $.directive_punctuation, $.directive_block, parens($, repeat($._directive_tree)),
      brackets($, repeat($._directive_tree)), seq(alias($._query_open, '$('), repeat($._directive_tree), alias($._paren_close, ')')),
    ),
    directive_punctuation: () => token(choice(
      '<=>?', '<=>', '=>', '->', '::', '...', '??', '||', '&&', '!=', '==', '<=', '>=',
      /[.,;:@&!?=<>+*%|\/-]/, '_',
    )),
    tokens_directive: ($) => seq('@tokens', done($.tokens_block)),
    tokens_block: ($) => block($, $.token_definition, $.token_export, $.token_override),
    token_definition: ($) => seq($.token_path, ':', field('value', continuation($, $._expression)), end($)),
    token_export: ($) => seq('export', $.token_path, ':', field('type', continuation($, $.type)), initializer($), end($)),
    token_override: ($) => seq('override', $.namespaced_token_path, ':', field('value', continuation($, $._expression)), end($)),
    style_facts_directive: ($) => seq('@style-facts', done($.style_facts_block)),
    style_facts_block: ($) => block($, $.style_fact),
    style_fact: ($) => seq(typedName($, $._key), end($)),
    focus_directive: ($) => seq('@focus', done($.focus_block)),
    focus_block: ($) => block($, $.context_entry),

    reference: ($) => seq('&', field('name', $._bindable)),
    _path_ref: ($) => choice($._bindable, $.type_identifier, $.qualified_name, $.specialized_name),
    _name: ($) => choice($._name_segment, $.qualified_name),
    _name_segment: ($) => choice($._value_name, $.type_identifier),
    qualified_name: ($) => seq($._name_segment, '::', $._name),
    specialized_name: ($) => seq($._name_segment, '::', choice(
      seq($.type_arguments, optional(seq('::', $._name))), $.specialized_name,
    )),
    _local_binding: ($) => choice($._bindable, $.local_identifier, $.discard),
    _bindable: ($) => alias(choice(reserved('bindable', $._word), $._snake_word, ...BINDABLE_CONTEXT_NAMES), $.identifier),
    _value_name: ($) => choice($.identifier, alias(choice(...CONTEXTUAL_NAMES), $.identifier)),
    _key: ($) => alias(choice($._word, $.kebab_key, 'command-context', ...CONTEXTUAL_NAMES), $.key),
    kebab_key: () => /[a-z][a-z0-9]*(?:-[a-z0-9]+)+/,
    identifier: ($) => choice($._word, $._snake_word),
    _word: () => /[a-z][a-z0-9]*/,
    _snake_word: () => /[a-z][a-z0-9]*(?:_[a-z0-9]+)+/,
    type_identifier: () => /[A-Z][A-Za-z0-9]*/,
    local_identifier: () => /_[a-z][a-z0-9]*(?:_[a-z0-9]+)*/,
    discard: () => '_',
    line_comment: () => token(seq('//', /[^\r\n]*/)),
    doc_comment: () => token(seq('///', /[^\r\n]*/)),
  },
});
