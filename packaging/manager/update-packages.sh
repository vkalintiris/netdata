# The part of netdata-updater.sh for systems with a package manager.

apt() { DEBIAN_FRONTEND=noninteractive apt-get -y -o DPkg::Lock::Timeout=600 "$@" < /dev/null; }

# Prints the version of the newest package, or nothing if that is installed.
available() {
  case "${manager}" in
    apt-get) apt-get --just-print --only-upgrade install netdata 2> /dev/null |
      sed -n 's/^Inst netdata \(\[[^]]*] \)\{0,1\}(\([^ ]*\) .*/\2/p' ;;
    dnf | yum) "${manager}" -q check-update netdata 2> /dev/null | awk '/^netdata[. ]/ { print $2; exit }' ;;
    zypper) zypper --non-interactive --quiet list-updates 2> /dev/null |
      awk -F'|' '{ gsub(/ /, "") } $3 == "netdata" { print $5; exit }' ;;
  esac
}

refresh() {
  case "${manager}" in
    apt-get) apt update ;;
    dnf)
      # It only gets lists that have expired, by default after two days. Those of others can stay as they are. A mirror can
      # have another name.
      dnf -y --refresh --repo='netdata*' makecache > /dev/null 2>&1
      dnf -y makecache
      ;;
    yum) yum -y makecache fast ;;
    zypper) zypper --non-interactive --gpg-auto-import-keys refresh ;;
  esac
}

upgrade() { # PACKAGE
  case "${manager}" in
    # Without these options a changed configuration file would make it ask, and stop in the middle.
    apt-get) apt -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold --only-upgrade install "$1" ;;
    dnf | yum) "${manager}" -y upgrade "$1" ;;
    zypper) zypper --non-interactive update "$1" ;;
  esac
}

installed() {
  case "${manager}" in
    apt-get) [ "$(dpkg-query -W -f '${db:Status-Status}' "$1" 2> /dev/null)" = installed ] ;;
    *) rpm -q "$1" > /dev/null 2>&1 ;;
  esac
}

update() {
  manager=
  for candidate in @UPDATER_TOOLS@; do
    if command -v "${candidate}" > /dev/null 2>&1; then
      manager=${candidate}
      break
    fi
  done
  [ -n "${manager}" ] || fail "found no package manager"

  refresh || say "not all package lists could be updated"
  # It has the key and the address of the repository, and both can change.
  for package in netdata-repo netdata-repo-edge netdata-repo-preview; do
    if installed "${package}"; then
      upgrade "${package}" || fail "cannot update ${package}"
      refresh || say "not all package lists could be updated"
    fi
  done

  version=$(available)
  if [ -z "${version}" ]; then
    say "the package is up to date, or held back"
    return
  fi
  major=${version#*:}
  accept "${major%%.*}" "update the package yourself"
  upgrade netdata || fail "cannot update the package 'netdata'"
}
