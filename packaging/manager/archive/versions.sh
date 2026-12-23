# Versions sort as in nd-release: the nightlies of a series come after its patch releases.
key() {
  echo "$1" | sed -n 's/^v\([0-9]*\)\.\([0-9]*\)\.\([0-9]*\)$/\1 \2 0 \3 0/p
    s/^v\([0-9]*\)\.\([0-9]*\)\.\([0-9]*\)-\([0-9]*\)-nightly$/\1 \2 1 \3 \4/p' |
    awk '{ printf "%09d%09d%d%09d%09d\n", $1, $2, $3, $4, $5 }'
}
is_newer() { # VERSION THAN
  [ "$(key "$1")" != "$(key "$2")" ] &&
    [ "$(printf '%s\n' "$(key "$1")" "$(key "$2")" | sort | tail -n 1)" = "$(key "$1")" ]
}
