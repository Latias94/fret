#include "tree_sitter/parser.h"

#include <stdlib.h>
#include <string.h>

// Order matches grammar.js externals.
enum Token {
    NEWLINE, SOFT_NEWLINE, IMPLICIT_END, BLOCK_COMMENT, COMMENT_NEWLINE,
    RAW_STRING, NUMBER, DIMENSION, PERCENTAGE, TUPLE_INDEX, COLOR,
    PAREN_OPEN, PAREN_CLOSE, BRACKET_OPEN, BRACKET_CLOSE, BLOCK_OPEN,
    SOFT_BRACE_OPEN, BRACE_CLOSE, ANGLE_OPEN, ANGLE_CLOSE, DOLLAR, AMP,
    FORMAT_OPEN, FORMAT_TEXT, ESCAPED_BRACE, FORMAT_CLOSE, INTERPOLATION_OPEN,
    INTERPOLATION_CLOSE, FORMAT_PRECISION, RECOVERY,
};

enum Frame { HARD, PAREN, BRACKET, SOFT_BRACE, ANGLE, FORMAT, INTERPOLATION };

// The parser selects the delimiter's role. Hard blocks still terminate items
// on physical newlines when nested inside soft groups.
typedef struct {
    uint8_t frames[TREE_SITTER_SERIALIZATION_BUFFER_SIZE];
    unsigned depth;
} Scanner;

void *tree_sitter_fret_external_scanner_create(void) {
    return calloc(1, sizeof(Scanner));
}

void tree_sitter_fret_external_scanner_destroy(void *payload) {
    free(payload);
}

unsigned tree_sitter_fret_external_scanner_serialize(void *payload, char *buffer) {
    const Scanner *scanner = payload;
    memcpy(buffer, scanner->frames, scanner->depth);
    return scanner->depth;
}

void tree_sitter_fret_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {
    Scanner *scanner = payload;
    scanner->depth = length;
    if (length) {
        memcpy(scanner->frames, buffer, length);
    }
}

static void advance(TSLexer *lexer) {
    lexer->advance(lexer, false);
}

static bool emit(TSLexer *lexer, enum Token token) {
    lexer->result_symbol = token;
    return true;
}

static enum Frame frame(const Scanner *scanner) {
    return scanner->depth ? scanner->frames[scanner->depth - 1] : HARD;
}

static bool push(Scanner *scanner, TSLexer *lexer, enum Token token, enum Frame next) {
    if (scanner->depth == sizeof(scanner->frames)) {
        return false;
    }
    scanner->frames[scanner->depth++] = next;
    return emit(lexer, token);
}

static bool open(Scanner *scanner, TSLexer *lexer, enum Token token, enum Frame next) {
    advance(lexer);
    return push(scanner, lexer, token, next);
}

static bool close(Scanner *scanner, TSLexer *lexer, enum Token token, enum Frame expected) {
    if (!scanner->depth || frame(scanner) != expected) {
        return false;
    }
    scanner->depth--;
    advance(lexer);
    return emit(lexer, token);
}

static bool digit(int32_t ch) {
    return ch >= '0' && ch <= '9';
}

static bool word_start(int32_t ch) {
    return (ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') || ch == '_';
}

static bool word_char(int32_t ch) {
    return word_start(ch) || digit(ch);
}

static bool hex(int32_t ch) {
    return digit(ch) || (ch >= 'a' && ch <= 'f') || (ch >= 'A' && ch <= 'F');
}

static bool forbidden_control(int32_t ch) {
    return ch < 0 || (ch < 0x20 && ch != '\t' && ch != '\n') ||
        (ch >= 0x7f && ch <= 0x9f) || ch == 0x061c || (ch >= 0x200b && ch <= 0x200f) ||
        (ch >= 0x202a && ch <= 0x202e) || ch == 0x2060 || (ch >= 0x2066 && ch <= 0x2069) || ch == 0xfeff;
}

static bool consume_text(TSLexer *lexer) {
    int32_t ch = lexer->lookahead;
    advance(lexer);
    return ch == '\r' ? lexer->lookahead == '\n' : !forbidden_control(ch);
}

static bool scan_comment(TSLexer *lexer, const bool *valid, bool soft) {
    advance(lexer);
    if (lexer->lookahead != '*') {
        return false;
    }
    advance(lexer);
    size_t depth = 1;
    bool multiline = false;
    while (!lexer->eof(lexer)) {
        int32_t ch = lexer->lookahead;
        multiline |= ch == '\n';
        if (!consume_text(lexer)) {
            return false;
        }
        if (ch == '/' && lexer->lookahead == '*') {
            depth++;
            advance(lexer);
        } else if (ch == '*' && lexer->lookahead == '/') {
            advance(lexer);
            if (--depth == 0) {
                enum Token token = multiline && !soft ? COMMENT_NEWLINE : BLOCK_COMMENT;
                return valid[token] && emit(lexer, token);
            }
        }
    }
    return false;
}

static bool scan_raw_string(TSLexer *lexer) {
    advance(lexer);
    size_t hashes = 0;
    while (lexer->lookahead == '#') {
        hashes++;
        advance(lexer);
    }
    if (lexer->lookahead != '"') {
        return false;
    }
    advance(lexer);
    while (!lexer->eof(lexer)) {
        int32_t ch = lexer->lookahead;
        if (!consume_text(lexer)) {
            return false;
        }
        if (ch == '"') {
            size_t seen = 0;
            while (seen < hashes && lexer->lookahead == '#') {
                seen++;
                advance(lexer);
            }
            if (seen == hashes) {
                return emit(lexer, RAW_STRING);
            }
        }
    }
    return false;
}

static bool scan_color(TSLexer *lexer) {
    size_t digits = 0;
    advance(lexer);
    while (hex(lexer->lookahead)) {
        digits++;
        advance(lexer);
    }
    return !word_char(lexer->lookahead) && (digits == 3 || digits == 4 || digits == 6 || digits == 8) &&
        emit(lexer, COLOR);
}

static bool scan_tuple_index(TSLexer *lexer) {
    bool zero = lexer->lookahead == '0';
    advance(lexer);
    if (zero && digit(lexer->lookahead)) {
        return false;
    }
    while (digit(lexer->lookahead)) {
        advance(lexer);
    }
    return !word_char(lexer->lookahead) && lexer->lookahead != '%' && emit(lexer, TUPLE_INDEX);
}

static bool scan_digits(TSLexer *lexer, uint64_t *value, bool *overflow) {
    while (digit(lexer->lookahead)) {
        uint64_t next = (uint64_t)(lexer->lookahead - '0');
        *overflow |= *value > (UINT64_MAX - next) / 10;
        *value = *value * 10 + next;
        advance(lexer);
        if (lexer->lookahead == '_') {
            advance(lexer);
            if (!digit(lexer->lookahead)) {
                return false;
            }
        }
    }
    return true;
}

static bool scan_number(TSLexer *lexer, const bool *valid) {
    static const char *const units[] = {
        "px", "dp", "rem", "vw", "vh", "vmin", "vmax", "fr", "x", "ms", "s", "deg", "rad", "turn",
    };
    uint64_t value = 0;
    bool overflow = false;
    if (!scan_digits(lexer, &value, &overflow)) {
        return false;
    }
    bool fractional = false;
    if (lexer->lookahead == '.') {
        lexer->mark_end(lexer);
        advance(lexer);
        if (!digit(lexer->lookahead)) {
            return valid[NUMBER] && emit(lexer, NUMBER);
        }
        fractional = true;
        if (!scan_digits(lexer, &value, &overflow)) {
            return false;
        }
    }
    lexer->mark_end(lexer);
    if (lexer->lookahead == '%') {
        advance(lexer);
        lexer->mark_end(lexer);
        return valid[PERCENTAGE] && emit(lexer, PERCENTAGE);
    }
    if (!word_char(lexer->lookahead)) {
        return valid[NUMBER] && emit(lexer, NUMBER);
    }
    char unit[5] = {0};
    size_t count = 0;
    while (word_char(lexer->lookahead) && count < sizeof(unit) - 1) {
        unit[count++] = (char)lexer->lookahead;
        advance(lexer);
    }
    if (!valid[DIMENSION] || word_char(lexer->lookahead)) {
        return false;
    }
    lexer->mark_end(lexer);
    if (strcmp(unit, "u64") == 0) {
        return !fractional && !overflow && emit(lexer, DIMENSION);
    }
    for (size_t i = 0; i < sizeof(units) / sizeof(units[0]); i++) {
        if (strcmp(unit, units[i]) == 0) {
            return emit(lexer, DIMENSION);
        }
    }
    return false;
}

static bool scan_precision(TSLexer *lexer) {
    advance(lexer);
    if (lexer->lookahead != '.') {
        return false;
    }
    advance(lexer);
    unsigned digits = 0;
    unsigned precision = 0;
    while (digit(lexer->lookahead) && digits < 2) {
        precision = precision * 10 + (unsigned)(lexer->lookahead - '0');
        digits++;
        advance(lexer);
    }
    return digits && !word_char(lexer->lookahead) && precision <= 18 && emit(lexer, FORMAT_PRECISION);
}

static bool scan_format(Scanner *scanner, TSLexer *lexer, const bool *valid) {
    int32_t ch = lexer->lookahead;
    if (ch == '"') {
        return valid[FORMAT_CLOSE] && close(scanner, lexer, FORMAT_CLOSE, FORMAT);
    }
    if (ch == '{' || ch == '}') {
        advance(lexer);
        if (lexer->lookahead == ch && valid[ESCAPED_BRACE]) {
            advance(lexer);
            return emit(lexer, ESCAPED_BRACE);
        }
        return ch == '{' && valid[INTERPOLATION_OPEN] && push(scanner, lexer, INTERPOLATION_OPEN, INTERPOLATION);
    }
    bool text = false;
    while (valid[FORMAT_TEXT] && !lexer->eof(lexer) && ch != '"' && ch != '{' && ch != '}' &&
           ch != '\\' && ch != '\n' && !forbidden_control(ch)) {
        text = true;
        advance(lexer);
        ch = lexer->lookahead;
    }
    return text && emit(lexer, FORMAT_TEXT);
}

static bool scan_adjacent_name(TSLexer *lexer, enum Token token) {
    advance(lexer);
    return word_start(lexer->lookahead) && emit(lexer, token);
}

bool tree_sitter_fret_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid) {
    Scanner *scanner = payload;
    if (valid[RECOVERY]) {
        return false;
    }
    enum Frame current = frame(scanner);
    if (current == FORMAT) {
        return scan_format(scanner, lexer, valid);
    }
    while (lexer->lookahead == ' ' || lexer->lookahead == '\t') {
        lexer->advance(lexer, true);
    }
    if (valid[IMPLICIT_END] && (lexer->lookahead == '}' || lexer->eof(lexer))) {
        return emit(lexer, IMPLICIT_END);
    }
    if (digit(lexer->lookahead)) {
        if (valid[TUPLE_INDEX]) {
            return scan_tuple_index(lexer);
        }
        if (valid[NUMBER] || valid[DIMENSION] || valid[PERCENTAGE]) {
            return scan_number(lexer, valid);
        }
    }
    switch (lexer->lookahead) {
        case '\r':
        case '\n': {
            enum Token token = current == HARD ? NEWLINE : SOFT_NEWLINE;
            if (!valid[token]) return false;
            if (lexer->lookahead == '\r') {
                advance(lexer);
                if (lexer->lookahead != '\n') return false;
            }
            advance(lexer);
            return emit(lexer, token);
        }
        case '/':
            return (valid[BLOCK_COMMENT] || valid[COMMENT_NEWLINE]) && scan_comment(lexer, valid, current != HARD);
        case '#':
            return valid[COLOR] && scan_color(lexer);
        case 'r':
            return valid[RAW_STRING] && scan_raw_string(lexer);
        case 'f':
            if (!valid[FORMAT_OPEN]) return false;
            advance(lexer);
            return lexer->lookahead == '"' && open(scanner, lexer, FORMAT_OPEN, FORMAT);
        case '$':
            return valid[DOLLAR] && scan_adjacent_name(lexer, DOLLAR);
        case '&':
            return valid[AMP] && scan_adjacent_name(lexer, AMP);
        case ':':
            return current == INTERPOLATION && valid[FORMAT_PRECISION] && scan_precision(lexer);
        case '(':
            return valid[PAREN_OPEN] && open(scanner, lexer, PAREN_OPEN, PAREN);
        case ')':
            return valid[PAREN_CLOSE] && close(scanner, lexer, PAREN_CLOSE, PAREN);
        case '[':
            return valid[BRACKET_OPEN] && open(scanner, lexer, BRACKET_OPEN, BRACKET);
        case ']':
            return valid[BRACKET_CLOSE] && close(scanner, lexer, BRACKET_CLOSE, BRACKET);
        case '{':
            if (valid[BLOCK_OPEN]) return open(scanner, lexer, BLOCK_OPEN, HARD);
            return valid[SOFT_BRACE_OPEN] && open(scanner, lexer, SOFT_BRACE_OPEN, SOFT_BRACE);
        case '}':
            if (current == INTERPOLATION) {
                return valid[INTERPOLATION_CLOSE] && close(scanner, lexer, INTERPOLATION_CLOSE, INTERPOLATION);
            }
            return valid[BRACE_CLOSE] && (current == HARD || current == SOFT_BRACE) &&
                close(scanner, lexer, BRACE_CLOSE, current);
        case '<':
            return valid[ANGLE_OPEN] && open(scanner, lexer, ANGLE_OPEN, ANGLE);
        case '>':
            return valid[ANGLE_CLOSE] && close(scanner, lexer, ANGLE_CLOSE, ANGLE);
        default:
            return false;
    }
}
