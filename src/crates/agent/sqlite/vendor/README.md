`sqlite3recover.c`, `sqlite3recover.h` and `dbdata.c` are `ext/recover` of SQLite 3.54.1 (public domain), unchanged,
as the C daemon builds it (`packaging/cmake/Modules/NetdataSQLite.cmake`). `libsqlite3-sys` does not ship them.
`recover.c` is ours: it builds them together with a private copy of the bundled SQLite.
