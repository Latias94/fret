#include "tree_sitter/parser.h"

#include <stdlib.h>
#include <string.h>

enum Token {
    NEWLINE, SOFT_NEWLINE, IMPLICIT_END, BLOCK_COMMENT, COMMENT_NEWLINE,
    SELECTOR_END, ARM_START, ARM_ARROW,
    RAW_STRING, PAREN_OPEN, PAREN_CLOSE, BRACKET_OPEN, BRACKET_CLOSE,
    BLOCK_OPEN, ROOT_BLOCK_OPEN, SOFT_BRACE_OPEN, BRACE_CLOSE, ANGLE_OPEN, ANGLE_CLOSE,
    QUERY_OPEN, FORMAT_OPEN, FORMAT_TEXT, ESCAPED_BRACE, FORMAT_CLOSE,
    INTERPOLATION_OPEN, INTERPOLATION_CLOSE, RECOVERY,
};

enum Frame {
    BLOCK, PAREN, BRACKET, SOFT_BRACE, ANGLE, FORMAT, INTERPOLATION, ARM,
};

// The parser chooses the delimiter's role. Its frame determines how the next
// physical newline is lexed, including hard item lists inside soft groups.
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
    return scanner->depth ? scanner->frames[scanner->depth - 1] : BLOCK;
}

static bool push(Scanner *scanner, TSLexer *lexer, enum Token token, enum Frame next) {
    if (scanner->depth == sizeof(scanner->frames)) {
        return false;
    }
    scanner->frames[scanner->depth++] = next;
    return emit(lexer, token);
}

static bool close(Scanner *scanner, TSLexer *lexer, enum Token token, enum Frame expected) {
    if (!scanner->depth || frame(scanner) != expected) {
        return false;
    }
    scanner->depth--;
    advance(lexer);
    return emit(lexer, token);
}

static bool scan_comment(TSLexer *lexer, const bool *valid, bool soft) {
    advance(lexer);
    if (lexer->lookahead != '*') {
        return false;
    }
    advance(lexer);
    unsigned depth = 1;
    bool multiline = false;
    while (!lexer->eof(lexer)) {
        int32_t ch = lexer->lookahead;
        multiline |= ch == '\n';
        advance(lexer);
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
    unsigned hashes = 0;
    while (lexer->lookahead == '#' && hashes < 16) {
        hashes++;
        advance(lexer);
    }
    if (lexer->lookahead != '"') {
        return false;
    }
    advance(lexer);
    while (!lexer->eof(lexer)) {
        int32_t ch = lexer->lookahead;
        advance(lexer);
        if (ch == '"') {
            unsigned seen = 0;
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

static bool scan_format(Scanner *scanner, TSLexer *lexer, const bool *valid) {
    int32_t ch = lexer->lookahead;
    if (ch == '"' && valid[FORMAT_CLOSE]) {
        return close(scanner, lexer, FORMAT_CLOSE, FORMAT);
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
           ch != '\\' && ch != '\r' && ch != '\n') {
        text = true;
        advance(lexer);
        ch = lexer->lookahead;
    }
    return text && emit(lexer, FORMAT_TEXT);
}

static bool begins_pattern(int32_t ch) {
    return ch == '(' || ch == '-' || ch == '#' || ch == '"' || ch == '_' ||
           (ch >= 'A' && ch <= 'Z') || (ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9');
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
    if (valid[SELECTOR_END]) {
        // End the predicate run before trivia can be consumed as an extra.
        int32_t ch = lexer->lookahead;
        if (ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n') {
            return emit(lexer, SELECTOR_END);
        }
        if (ch == '/') {
            lexer->mark_end(lexer);
            advance(lexer);
            return (lexer->lookahead == '/' || lexer->lookahead == '*') && emit(lexer, SELECTOR_END);
        }
    }
    while (lexer->lookahead == ' ' || lexer->lookahead == '\t') {
        lexer->advance(lexer, true);
    }
    if (valid[IMPLICIT_END] && (lexer->lookahead == '}' || lexer->eof(lexer))) {
        return emit(lexer, IMPLICIT_END);
    }
    if (valid[ARM_START] && current == BLOCK && begins_pattern(lexer->lookahead)) {
        return push(scanner, lexer, ARM_START, ARM);
    }

    bool soft = current != BLOCK;
    switch (lexer->lookahead) {
        case '\r':
        case '\n': {
            enum Token token = soft ? SOFT_NEWLINE : NEWLINE;
            if (!valid[token]) break;
            if (lexer->lookahead == '\r') {
                advance(lexer);
                if (lexer->lookahead != '\n') break;
            }
            advance(lexer);
            return emit(lexer, token);
        }
        case '/':
            if (valid[BLOCK_COMMENT] || valid[COMMENT_NEWLINE]) return scan_comment(lexer, valid, soft);
            break;
        case 'r':
            if (valid[RAW_STRING]) return scan_raw_string(lexer);
            break;
        case 'f':
            if (!valid[FORMAT_OPEN]) break;
            advance(lexer);
            if (lexer->lookahead != '"') break;
            advance(lexer);
            return push(scanner, lexer, FORMAT_OPEN, FORMAT);
        case '$':
            if (!valid[QUERY_OPEN]) break;
            advance(lexer);
            if (lexer->lookahead != '(') break;
            advance(lexer);
            return push(scanner, lexer, QUERY_OPEN, PAREN);
        case '(':
            if (!valid[PAREN_OPEN]) break;
            advance(lexer);
            return push(scanner, lexer, PAREN_OPEN, PAREN);
        case ')':
            if (valid[PAREN_CLOSE]) return close(scanner, lexer, PAREN_CLOSE, PAREN);
            break;
        case '[':
            if (!valid[BRACKET_OPEN]) break;
            advance(lexer);
            return push(scanner, lexer, BRACKET_OPEN, BRACKET);
        case ']':
            if (valid[BRACKET_CLOSE]) return close(scanner, lexer, BRACKET_CLOSE, BRACKET);
            break;
        case '{':
            if (valid[ROOT_BLOCK_OPEN]) {
                advance(lexer);
                return push(scanner, lexer, ROOT_BLOCK_OPEN, BLOCK);
            }
            if (!valid[BLOCK_OPEN] && !valid[SOFT_BRACE_OPEN]) break;
            advance(lexer);
            return valid[BLOCK_OPEN]
                ? push(scanner, lexer, BLOCK_OPEN, BLOCK)
                : push(scanner, lexer, SOFT_BRACE_OPEN, SOFT_BRACE);
        case '}':
            if (valid[INTERPOLATION_CLOSE] && current == INTERPOLATION) {
                return close(scanner, lexer, INTERPOLATION_CLOSE, INTERPOLATION);
            }
            if (valid[BRACE_CLOSE] && (current == BLOCK || current == SOFT_BRACE)) {
                return close(scanner, lexer, BRACE_CLOSE, current);
            }
            break;
        case '<':
            if (!valid[ANGLE_OPEN]) break;
            advance(lexer);
            return push(scanner, lexer, ANGLE_OPEN, ANGLE);
        case '>':
            if (valid[ANGLE_CLOSE]) return close(scanner, lexer, ANGLE_CLOSE, ANGLE);
            break;
        case '=':
            if (!valid[ARM_ARROW] || current != ARM) break;
            advance(lexer);
            if (lexer->lookahead == '>') return close(scanner, lexer, ARM_ARROW, ARM);
            break;
    }
    return false;
}
