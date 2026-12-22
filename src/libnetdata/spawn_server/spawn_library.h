// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_SPAWN_LIBRARY_H
#define NETDATA_SPAWN_LIBRARY_H

#include "../exit/exit_initiated.h"

BUFFER *argv_to_cmdline_buffer(const char **argv);

// Splits a line into words with the quoting and comment rules of the POSIX shell, without expanding anything.
// Sets *shell_syntax when an unquoted character has a special meaning for the shell.
// Returns a NULL-terminated array to be released with a single freez(), or NULL if a quote is not closed.
const char **arguments_split(const char *line, bool *shell_syntax);

#endif //NETDATA_SPAWN_LIBRARY_H
