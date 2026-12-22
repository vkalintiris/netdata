// SPDX-License-Identifier: GPL-3.0-or-later

#include "../libnetdata.h"
#include "spawn_library.h"

BUFFER *argv_to_cmdline_buffer(const char **argv) {
    BUFFER *wb = buffer_create(0, NULL);

    for(size_t i = 0; argv[i] ;i++) {
        const char *s = argv[i];
        size_t len = strlen(s);
        buffer_need_bytes(wb, len * 2 + 1);

        bool needs_quotes = false;
        for(const char *c = s; !needs_quotes && *c ; c++) {
            switch(*c) {
                case ' ':
                case '\v':
                case '\t':
                case '\n':
                case '"':
                    needs_quotes = true;
                    break;

                default:
                    break;
            }
        }

        if(needs_quotes && buffer_strlen(wb))
            buffer_strcat(wb, " \"");
        else if(buffer_strlen(wb))
            buffer_putc(wb, ' ');

        for(const char *c = s; *c ; c++) {
            switch(*c) {
                case '"':
                    buffer_putc(wb, '\\');
                    // fall through

                default:
                    buffer_putc(wb, *c);
                    break;
            }
        }

        if(needs_quotes)
            buffer_strcat(wb, "\"");
    }

    return wb;
}

const char **arguments_split(const char *line, bool *shell_syntax) {
    size_t len = strlen(line);
    // Words are separated, so there are at most (len + 1) / 2 of them. Their text and terminators fit in len + 1 bytes.
    size_t max_words = (len + 1) / 2;
    const char **words = mallocz((max_words + 1) * sizeof(*words) + len + 1);
    char *d = (char *)&words[max_words + 1];
    size_t count = 0;
    char quote = 0;
    bool in_word = false;
    *shell_syntax = false;

    for(const char *s = line; *s ;s++) {
        if(!quote && (*s == ' ' || *s == '\t' || *s == '\n')) {
            if(in_word) *d++ = '\0';
            in_word = false;
            continue;
        }

        if(*s == '\\' && s[1] == '\n' && quote != '\'') {
            s++;
            continue;
        }

        bool word_start = !in_word;
        if(word_start && *s == '#') { // a comment, up to the end of the line
            while(s[1] && s[1] != '\n') s++;
            continue;
        }

        if(word_start) {
            words[count++] = d;
            in_word = true;
        }

        if(quote ? *s == quote : (*s == '\'' || *s == '"')) {
            quote = quote ? 0 : *s;
            continue;
        }

        // Within double quotes, a backslash escapes only these characters.
        if(*s == '\\' && s[1] && quote != '\'' && (!quote || strchr("$`\"\\", s[1])))
            s++;
        else if((!quote && strchr("$`|&;<>()*?[{", *s)) || (quote == '"' && strchr("$`", *s)) ||
                (word_start && !quote && *s == '~'))
            *shell_syntax = true;

        *d++ = *s;
    }

    if(quote) {
        freez(words);
        return NULL;
    }

    if(in_word) *d = '\0';
    words[count] = NULL;
    return words;
}
