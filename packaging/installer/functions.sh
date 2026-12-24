#!/bin/sh

# SPDX-License-Identifier: GPL-3.0-or-later

# next unused error code: L0003

# make sure we have a UID
[ -z "${UID}" ] && UID="$(id -u)"
# -----------------------------------------------------------------------------

setup_terminal() {
  TPUT_RESET=""
  TPUT_BLACK=""
  TPUT_RED=""
  TPUT_GREEN=""
  TPUT_YELLOW=""
  TPUT_BLUE=""
  TPUT_PURPLE=""
  TPUT_CYAN=""
  TPUT_WHITE=""
  TPUT_BGBLACK=""
  TPUT_BGRED=""
  TPUT_BGGREEN=""
  TPUT_BGYELLOW=""
  TPUT_BGBLUE=""
  TPUT_BGPURPLE=""
  TPUT_BGCYAN=""
  TPUT_BGWHITE=""
  TPUT_BOLD=""
  TPUT_DIM=""
  TPUT_UNDERLINED=""
  TPUT_BLINK=""
  TPUT_INVERTED=""
  TPUT_STANDOUT=""
  TPUT_BELL=""
  TPUT_CLEAR=""

  # Is stderr on the terminal? If not, then fail
  test -t 2 || return 1

  if command -v tput 1> /dev/null 2>&1; then
    if [ $(($(tput colors 2> /dev/null))) -ge 8 ]; then
      # Enable colors
      TPUT_RESET="$(tput sgr 0)"
      # shellcheck disable=SC2034
      TPUT_BLACK="$(tput setaf 0)"
      # shellcheck disable=SC2034
      TPUT_RED="$(tput setaf 1)"
      TPUT_GREEN="$(tput setaf 2)"
      # shellcheck disable=SC2034
      TPUT_YELLOW="$(tput setaf 3)"
      # shellcheck disable=SC2034
      TPUT_BLUE="$(tput setaf 4)"
      # shellcheck disable=SC2034
      TPUT_PURPLE="$(tput setaf 5)"
      # shellcheck disable=SC2034
      TPUT_CYAN="$(tput setaf 6)"
      TPUT_WHITE="$(tput setaf 7)"
      # shellcheck disable=SC2034
      TPUT_BGBLACK="$(tput setab 0)"
      TPUT_BGRED="$(tput setab 1)"
      TPUT_BGGREEN="$(tput setab 2)"
      # shellcheck disable=SC2034
      TPUT_BGYELLOW="$(tput setab 3)"
      # shellcheck disable=SC2034
      TPUT_BGBLUE="$(tput setab 4)"
      # shellcheck disable=SC2034
      TPUT_BGPURPLE="$(tput setab 5)"
      # shellcheck disable=SC2034
      TPUT_BGCYAN="$(tput setab 6)"
      # shellcheck disable=SC2034
      TPUT_BGWHITE="$(tput setab 7)"
      TPUT_BOLD="$(tput bold)"
      TPUT_DIM="$(tput dim)"
      # shellcheck disable=SC2034
      TPUT_UNDERLINED="$(tput smul)"
      # shellcheck disable=SC2034
      TPUT_BLINK="$(tput blink)"
      # shellcheck disable=SC2034
      TPUT_INVERTED="$(tput rev)"
      # shellcheck disable=SC2034
      TPUT_STANDOUT="$(tput smso)"
      # shellcheck disable=SC2034
      TPUT_BELL="$(tput bel)"
      # shellcheck disable=SC2034
      TPUT_CLEAR="$(tput clear)"
    fi
  fi

  return 0
}
setup_terminal || echo > /dev/null

progress() {
  echo >&2 " --- ${TPUT_DIM}${TPUT_BOLD}${*}${TPUT_RESET} --- "
}

check_for_curl() {
  if [ -z "${curl}" ]; then
    curl="$(PATH="${PATH}:/opt/netdata/bin" command -v curl 2>/dev/null && true)"
  fi
}

get() {
  url="${1}"
  checked=0
  succeeded=0

  check_for_curl

  if [ -n "${curl}" ]; then
    checked=1

    if "${curl}" -q -o - -sSL --connect-timeout 10 --retry 3 "${url}"; then
      succeeded=1
    fi
  fi

  if [ "${succeeded}" -eq 0 ]; then
    if command -v wget > /dev/null 2>&1; then
      checked=1

      if wget -T 15 -O - "${url}"; then
        succeeded=1
      fi
    fi
  fi

  if [ "${succeeded}" -eq 1 ]; then
    return 0
  elif [ "${checked}" -eq 1 ]; then
    return 1
  else
    fatal "I need curl or wget to proceed, but neither is available on this system." "L0002"
  fi
}

download_file() {
  url="${1}"
  dest="${2}"
  name="${3}"
  opt="${4}"

  check_for_curl

  if [ -n "${curl}" ]; then
    checked=1

    if run "${curl}" -q -sSL --connect-timeout 10 --retry 3 --output "${dest}" "${url}"; then
      succeeded=1
    else
      rm -f "${dest}"
    fi
  fi

  if [ "${succeeded}" -eq 0 ]; then
    if command -v wget > /dev/null 2>&1; then
      checked=1

      if run wget -T 15 -O "${dest}" "${url}"; then
        succeeded=1
      fi
    fi
  fi

  if [ "${succeeded}" -eq 1 ]; then
    return 0
  elif [ "${checked}" -eq 1 ]; then
    return 1
  else
    echo >&2
    echo >&2 "Downloading ${name} from '${url}' failed because of missing mandatory packages."
    if [ -n "$opt" ]; then
      echo >&2 "Either add packages or disable it by issuing '--disable-${opt}' in the installer"
    fi
    echo >&2

    run_failed "I need curl or wget to proceed, but neither is available on this system."
  fi
}

# -----------------------------------------------------------------------------
# external component handling

fetch_and_verify() {
  component="${1}"
  url="${2}"
  base_name="${3}"
  tmp="${4}"
  override="${5}"

  if [ -z "${override}" ]; then
    download_file "${url}" "${tmp}/${base_name}" "${component}"
  else
    progress "Using provided ${component} archive ${override}"
    run cp "${override}" "${tmp}/${base_name}"
  fi

  if [ ! -f "${tmp}/${base_name}" ] || [ ! -s "${tmp}/${base_name}" ]; then
    run_failed "Unable to find usable archive for ${component}"
    return 1
  fi

  grep "${base_name}\$" "${INSTALLER_DIR}/packaging/${component}.checksums" > "${tmp}/sha256sums.txt" 2> /dev/null

  # Checksum validation
  if ! (cd "${tmp}" && safe_sha256sum -c "sha256sums.txt"); then
    run_failed "${component} files checksum validation failed."
    return 1
  fi
}

# -----------------------------------------------------------------------------

netdata_banner() {
    l1="  ^" \
    l2="  |.-.   .-.   .-.   .-.   .-.   .-.   .-.   .-.   .-.   .-.   .-.   .-.   .-" \
    l4="  +----+-----+-----+-----+-----+-----+-----+-----+-----+-----+-----+-----+--->" \
    space="  "
    l3f="  |   '-'   '-'   '-'   '-'   '-'"
    l3e="               '-'   '-'   '-'   '-'   '-'   "

    netdata="netdata"
    chartcolor="${TPUT_DIM}"

  echo >&2
  echo >&2 "${chartcolor}${l1}${TPUT_RESET}"
  echo >&2 "${chartcolor}${l2%-.   .-.   .-.   .-.   .-.   .-.   .-.   .-}${space}${TPUT_RESET}${TPUT_BOLD}${TPUT_GREEN}${netdata}${TPUT_RESET}${chartcolor}${l2#  |.-.   .-.   .-.   .-.   .-.   .-.   .-. }${TPUT_RESET}"
  echo >&2 "${chartcolor}${l3f}${l3e}${TPUT_RESET}"
  echo >&2 "${chartcolor}${l4}${TPUT_RESET}"
  echo >&2
}

# -----------------------------------------------------------------------------
# Feature management and configuration commands

enable_feature() {
  NETDATA_CMAKE_OPTIONS="$(echo "${NETDATA_CMAKE_OPTIONS}" | sed -e "s/-DENABLE_${1}=Off[[:space:]]*//g" -e "s/-DENABLE_${1}=On[[:space:]]*//g")"
  if [ "${2}" -eq 1 ]; then
    NETDATA_CMAKE_OPTIONS="$(echo "${NETDATA_CMAKE_OPTIONS}" | sed "s/$/ -DENABLE_${1}=On/")"
  else
    NETDATA_CMAKE_OPTIONS="$(echo "${NETDATA_CMAKE_OPTIONS}" | sed "s/$/ -DENABLE_${1}=Off/")"
  fi
}

check_for_module() {
  if [ -z "${pkgconf}" ]; then
    pkgconf="$(command -v pkgconf 2>/dev/null)"
    [ -z "${pkgconf}" ] && pkgconf="$(command -v pkg-config 2>/dev/null)"
    [ -z "${pkgconf}" ] && fatal "Unable to find a usable pkgconf/pkg-config command, cannot build Netdata." I0013
  fi

  "${pkgconf}" "${1}"
  return "${?}"
}

check_for_feature() {
  feature_name="${1}"
  feature_state="${2}"
  shift 2
  feature_modules="${*}"

  if [ -z "${feature_state}" ]; then
    # shellcheck disable=SC2086
    if check_for_module ${feature_modules}; then
      enable_feature "${feature_name}" 1
    else
      enable_feature "${feature_name}" 0
    fi
  else
    enable_feature "${feature_name}" "${feature_state}"
  fi
}

prepare_cmake_options() {
  NETDATA_CMAKE_OPTIONS="-S ./ -B ${NETDATA_BUILD_DIR} ${CMAKE_OPTS} ${NETDATA_USER:+-DNETDATA_USER=${NETDATA_USER}} ${NETDATA_CMAKE_OPTIONS} "

  # Keep forwarding the install prefix even when it is empty.
  # This installer uses an empty prefix for /usr/... destinations instead of
  # CMake's /usr/local default.
  # shellcheck disable=SC2034
  NETDATA_CMAKE_INSTALL_PREFIX_OPTION="-DCMAKE_INSTALL_PREFIX=${NETDATA_PREFIX-}"
  # shellcheck disable=SC2034
  NETDATA_WINDOWS_PATH_PREFIX_OPTION=

  #
  # Do not append either prefix-related option to NETDATA_CMAKE_OPTIONS,
  # because that variable is later expanded as a space-delimited string and
  # path values may contain spaces. Keep them as dedicated variables so
  # callers can pass them as separately quoted arguments.

  if [ -n "${NETDATA_WINDOWS_PATH_PREFIX:-}" ]; then
    # shellcheck disable=SC2034
    NETDATA_WINDOWS_PATH_PREFIX_OPTION="-DNETDATA_WINDOWS_PATH_PREFIX=${NETDATA_WINDOWS_PATH_PREFIX}"
  fi

  NEED_OLD_CXX=0

  if [ "${FORCE_LEGACY_CXX:-0}" -eq 1 ]; then
    NEED_OLD_CXX=1
  else
    if command -v gcc >/dev/null 2>&1; then
      if [ "$(gcc --version | head -n 1 | sed 's/(.*) //' | cut -f 2 -d ' ' | cut -f 1 -d '.')" -lt 5 ]; then
        NEED_OLD_CXX=1
      fi
    fi

    if command -v clang >/dev/null 2>&1; then
      if [ "$(clang --version | head -n 1 | cut -f 3 -d ' ' | cut -f 1 -d '.')" -lt 4 ]; then
        NEED_OLD_CXX=1
      fi
    fi
  fi

  if [ "${NEED_OLD_CXX}" -eq 1 ]; then
    NETDATA_CMAKE_OPTIONS="${NETDATA_CMAKE_OPTIONS} -DUSE_CXX_11=On"
  fi

  if [ -n "${NETDATA_ENABLE_LTO}" ]; then
    if [ "${NETDATA_ENABLE_LTO}" -eq 1 ]; then
      NETDATA_CMAKE_OPTIONS="${NETDATA_CMAKE_OPTIONS} -DCMAKE_INTERPROCEDURAL_OPTIMIZATION=On -DUSE_LTO=On"
    else
      NETDATA_CMAKE_OPTIONS="${NETDATA_CMAKE_OPTIONS} -DCMAKE_INTERPROCEDURAL_OPTIMIZATION=Off -DUSE_LTO=Off"
    fi
  fi

  if [ "${ENABLE_GO:-1}" -eq 1 ]; then
    enable_feature PLUGIN_GO 1
  else
    enable_feature PLUGIN_GO 0
  fi

  if [ "${ENABLE_PYTHON:-1}" -eq 1 ]; then
    enable_feature PLUGIN_PYTHON 1
  else
    enable_feature PLUGIN_PYTHON 0
  fi

  if [ "${ENABLE_CHARTS:-1}" -eq 1 ]; then
    enable_feature PLUGIN_CHARTS 1
  else
    enable_feature PLUGIN_CHARTS 0
  fi

  if [ "${USE_SYSTEM_PROTOBUF:-0}" -eq 1 ]; then
    enable_feature BUNDLED_PROTOBUF 0
  else
    enable_feature BUNDLED_PROTOBUF 1
  fi

  if [ -z "${ENABLE_SYSTEMD_JOURNAL}" ]; then
    if check_for_module libsystemd; then
      if check_for_module libelogind; then
        ENABLE_SYSTEMD_JOURNAL=0
      else
        ENABLE_SYSTEMD_JOURNAL=1
      fi
    else
      ENABLE_SYSTEMD_JOURNAL=0
    fi
  fi

  enable_feature PLUGIN_SYSTEMD_JOURNAL "${ENABLE_SYSTEMD_JOURNAL}"

  if [ "${ENABLE_SYSTEMD_JOURNAL}" -eq 1 ] && [ -n "${USE_RUST_JOURNAL_FILE}" ]; then
    enable_feature NETDATA_JOURNAL_FILE_READER 1
  else
    enable_feature NETDATA_JOURNAL_FILE_READER 0
  fi

  if check_for_module 'libsystemd >= 221'; then
    enable_feature PLUGIN_SYSTEMD_UNITS 1
  else
    enable_feature PLUGIN_SYSTEMD_UNITS 0
  fi

  if command -v cups-config >/dev/null 2>&1 || check_for_module libcups || check_for_module cups; then
    ENABLE_CUPS=1
  else
    ENABLE_CUPS=0
  fi

  enable_feature PLUGIN_CUPS "${ENABLE_CUPS}"

  IS_LINUX=0
  [ "$(uname -s)" = "Linux" ] && IS_LINUX=1
  IS_LINUX_OR_FREEBSD="${IS_LINUX}"
  [ "$(uname -s)" = "FreeBSD" ] && IS_LINUX_OR_FREEBSD=1
  IS_LINUX_OR_FREEBSD_OR_DARWIN="${IS_LINUX_OR_FREEBSD}"
  [ "$(uname -s)" = "Darwin" ] && IS_LINUX_OR_FREEBSD_OR_DARWIN=1
  enable_feature PLUGIN_DEBUGFS "${IS_LINUX}"
  enable_feature PLUGIN_PERF "${IS_LINUX}"
  enable_feature PLUGIN_SLABINFO "${IS_LINUX}"
  enable_feature PLUGIN_CGROUP_NETWORK "${IS_LINUX}"
  enable_feature PLUGIN_LOCAL_LISTENERS "${IS_LINUX}"
  enable_feature PLUGIN_NETWORK_VIEWER "${IS_LINUX_OR_FREEBSD_OR_DARWIN}"
  enable_feature PLUGIN_EBPF "${ENABLE_EBPF:-0}"
  enable_feature PLUGIN_EBPF_DEV "${ENABLE_EBPF_DEV:-0}"

  if runs_through_manager; then
    enable_feature ND_MANAGER 1
  fi

  enable_feature BUNDLED_JSONC "${NETDATA_BUILD_JSON_C:-0}"
  enable_feature DBENGINE "${ENABLE_DBENGINE:-1}"
  enable_feature ML "${NETDATA_ENABLE_ML:-1}"
  enable_feature PLUGIN_APPS "${ENABLE_APPS:-1}"
  enable_feature PLUGIN_NETFLOW "${ENABLE_NETFLOW:-0}"
  enable_feature PLUGIN_OTEL "${ENABLE_OTEL:-0}"
  enable_feature PLUGIN_IBM "${ENABLE_IBM:-0}"
  enable_feature PLUGIN_SCRIPTS "${ENABLE_SCRIPTS:-0}"
  enable_feature PLUGIN_STATSD "${ENABLE_STATSD:-0}"
  enable_feature PLUGIN_HA "${ENABLE_HA:-${IS_LINUX}}"
  enable_feature PLUGIN_WMI "${ENABLE_WMI:-${IS_LINUX}}"
  enable_feature PLUGIN_IPMI "${ENABLE_IPMI:-${IS_LINUX}}"
  enable_feature PLUGIN_DEM "${ENABLE_DEM:-${IS_LINUX}}"

  check_for_feature EXPORTER_PROMETHEUS_REMOTE_WRITE "${EXPORTER_PROMETHEUS}" snappy
  check_for_feature EXPORTER_MONGODB "${EXPORTER_MONGODB}" libmongoc-1.0
  check_for_feature PLUGIN_FREEIPMI "${ENABLE_FREEIPMI}" libipmimonitoring
  check_for_feature PLUGIN_NFACCT "${ENABLE_NFACCT}" libnetfilter_acct libnml
  check_for_feature PLUGIN_XENSTAT "${ENABLE_XENSTAT}" xenstat xenlight
}

# -----------------------------------------------------------------------------
# portable service command

service_cmd="$(command -v service 2> /dev/null || true)"
rcservice_cmd="$(command -v rc-service 2> /dev/null || true)"
systemctl_cmd="$(command -v systemctl 2> /dev/null || true)"
service() {

  cmd="${1}"
  action="${2}"

  if [ -n "${systemctl_cmd}" ]; then
    run "${systemctl_cmd}" "${action}" "${cmd}"
    return $?
  elif [ -n "${service_cmd}" ]; then
    run "${service_cmd}" "${cmd}" "${action}"
    return $?
  elif [ -n "${rcservice_cmd}" ]; then
    run "${rcservice_cmd}" "${cmd}" "${action}"
    return $?
  fi
  return 1
}

# -----------------------------------------------------------------------------
# portable pidof

safe_pidof() {
  pidof_cmd="$(command -v pidof 2> /dev/null)"
  if [ -n "${pidof_cmd}" ]; then
    ${pidof_cmd} "${@}"
    return $?
  else
    ps -acxo pid,comm |
      sed "s/^ *//g" |
      grep netdata |
      cut -d ' ' -f 1
    return $?
  fi
}

# -----------------------------------------------------------------------------
find_processors() {
  # Most UNIX systems have `nproc` as part of their userland (including Linux and BSD)
  if command -v nproc > /dev/null; then
    nproc && return
  fi

  # macOS has no nproc but it may have gnproc installed from Homebrew or from Macports.
  if command -v gnproc > /dev/null; then
    gnproc && return
  fi

  if [ -f "/proc/cpuinfo" ]; then
    # linux
    cpus=$(grep -c ^processor /proc/cpuinfo)
  else
  # freebsd
    cpus=$(sysctl hw.ncpu 2> /dev/null | grep ^hw.ncpu | cut -d ' ' -f 2)
  fi
  if [ -z "${cpus}" ] || [ $((cpus)) -lt 1 ]; then
    echo 1
  else
    echo "${cpus}"
  fi
}

# -----------------------------------------------------------------------------
exit_reason() {
  if [ -n "${NETDATA_SAVE_WARNINGS}" ]; then
    EXIT_REASON="${1}"
    EXIT_CODE="${2}"
    if [ -n "${NETDATA_PROPAGATE_WARNINGS}" ]; then
      if [ -n "${NETDATA_SCRIPT_STATUS_PATH}" ]; then
        {
          echo "EXIT_REASON=\"${EXIT_REASON}\""
          echo "EXIT_CODE=\"${EXIT_CODE}\""
          echo "NETDATA_WARNINGS=\"${NETDATA_WARNINGS}${SAVED_WARNINGS}\""
        } >> "${NETDATA_SCRIPT_STATUS_PATH}"
      else
        export EXIT_REASON
        export EXIT_CODE
        export NETDATA_WARNINGS="${NETDATA_WARNINGS}${SAVED_WARNINGS}"
      fi
    fi
  fi
}

fatal() {
  printf >&2 "%s ABORTED %s %s \n\n" "${TPUT_BGRED}${TPUT_WHITE}${TPUT_BOLD}" "${TPUT_RESET}" "${1}"
  if [ -n "${NETDATA_SAVE_WARNINGS}" ]; then
    SAVED_WARNINGS="${SAVED_WARNINGS}\n  - ${1}"
  fi
  exit_reason "${1}" "${2}"
  exit 1
}

warning() {
  printf >&2 "%s WARNING %s %s\n\n" "${TPUT_BGYELLOW}${TPUT_BLACK}${TPUT_BOLD}" "${TPUT_RESET}" "${1}"
  if [ -n "${NETDATA_SAVE_WARNINGS}" ]; then
    SAVED_WARNINGS="${SAVED_WARNINGS}\n  - ${1}"
  fi
}

run_ok() {
  printf >&2 "%s OK %s %s\n\n" "${TPUT_BGGREEN}${TPUT_WHITE}${TPUT_BOLD}" "${TPUT_RESET}" "${1:-''}"
}

run_failed() {
  printf >&2 "%s FAILED %s %s\n\n" "${TPUT_BGRED}${TPUT_WHITE}${TPUT_BOLD}" "${TPUT_RESET}" "${1:-''}"
  if [ -n "${NETDATA_SAVE_WARNINGS}" ] && [ -n "${1:-''}" ]; then
    SAVED_WARNINGS="${SAVED_WARNINGS}\n  - ${1}"
  fi
}

ESCAPED_PRINT_METHOD=
if printf "%s " test > /dev/null 2>&1; then
  ESCAPED_PRINT_METHOD="printfq"
fi
escaped_print() {
  if [ "${ESCAPED_PRINT_METHOD}" = "printfq" ]; then
    printf "%s " "${@}"
  else
    printf "%s" "${*}"
  fi
  return 0
}

run_logfile="/dev/null"
run() {
  local_user="${USER--}"
  local_dir="${PWD}"
  if [ "${UID}" = "0" ]; then
    info="[root ${local_dir}]# "
    info_console="[${TPUT_DIM}${local_dir}${TPUT_RESET}]# "
  else
    info="[${local_user} ${local_dir}]$ "
    info_console="[${TPUT_DIM}${local_dir}${TPUT_RESET}]$ "
  fi

  {
    printf "%s" "${info}"
    escaped_print "${@}"
    printf "%s" " ... "
  } >> "${run_logfile}"

  printf >&2 "%s" "${info_console}${TPUT_BOLD}${TPUT_YELLOW}"
  escaped_print >&2 "${@}"
  printf >&2 "%s\n" "${TPUT_RESET}"

  "${@}"

  ret=$?
  if [ ${ret} -ne 0 ]; then
    run_failed
    printf >> "${run_logfile}" "FAILED with exit code %s\n" "${ret}"
    if [ -n "${NETDATA_SAVE_WARNINGS}" ]; then
      SAVED_WARNINGS="${SAVED_WARNINGS}\n  - Command '${*}' failed with exit code ${ret}."
    fi
  else
    run_ok
    printf >> "${run_logfile}" "OK\n"
  fi

  return ${ret}
}

iscontainer() {
  # man systemd-detect-virt
  cmd=$(command -v systemd-detect-virt 2> /dev/null)
  if [ -n "${cmd}" ] && [ -x "${cmd}" ]; then
    "${cmd}" --container > /dev/null 2>&1 && return 0
  fi

  # /proc/1/sched exposes the host's pid of our init !
  # http://stackoverflow.com/a/37016302
  pid=$(head -n 1 /proc/1/sched 2> /dev/null | {
    # shellcheck disable=SC2034
    IFS='(),#:' read -r name pid th threads
    echo "$pid"
  })
  if [ -n "${pid}" ]; then
    pid=$((pid + 0))
    [ ${pid} -gt 1 ] && return 0
  fi

  # lxc sets environment variable 'container'
  # shellcheck disable=SC2154
  [ -n "${container}" ] && return 0

  # docker creates /.dockerenv
  # http://stackoverflow.com/a/25518345
  [ -f "/.dockerenv" ] && return 0

  # ubuntu and debian supply /bin/running-in-container
  # https://www.apt-browse.org/browse/ubuntu/trusty/main/i386/upstart/1.12.1-0ubuntu4/file/bin/running-in-container
  if [ -x "/bin/running-in-container" ]; then
    "/bin/running-in-container" > /dev/null 2>&1 && return 0
  fi

  return 1
}

get_os_key() {
  if [ -f /etc/os-release ]; then
    # shellcheck disable=SC1091
    . /etc/os-release || return 1
    echo "${ID}-${VERSION_ID}"

  elif [ -f /etc/redhat-release ]; then
    cat /etc/redhat-release
  else
    echo "unknown"
  fi
}

get_group(){
  group="${1:-}"

  [ -z "${group}" ] && return 1

  if command -v getent > /dev/null 2>&1; then
    getent group "${group}" && return 0
  fi

  if command -v dscl > /dev/null 2>&1; then
    if group_record="$(dscl . read /Groups/"${group}" 2>/dev/null)"; then
      gid="$(printf "%s\n" "${group_record}" | awk '/^PrimaryGroupID:/{print $2; exit}')"
      members="$(printf "%s\n" "${group_record}" | awk '
        /^GroupMembership:/ {
          for (i = 2; i <= NF; i++) {
            members = members ? members "," $i : $i
          }
        }
        END {
          print members
        }
      ')"
      case "${gid}" in
        ''|*[!0-9]*) ;;
        *)
          printf "%s:*:%s:%s\n" "${group}" "${gid}" "${members}"
          return 0
          ;;
      esac
    fi
  fi

  awk -F ':' -v group="${group}" '$1 == group { print; found = 1 } END { exit !found }' /etc/group
}

issystemd() {
  pids=''
  p=''
  myns=''
  ns=''
  systemctl=''

  # if there is no systemctl command, it is not systemd
  systemctl=$(command -v systemctl 2> /dev/null)
  if [ -z "${systemctl}" ] || [ ! -x "${systemctl}" ]; then
    return 1
  fi

  # Check the output of systemctl is-system-running.
  # If this reports 'offline', it’s not systemd. If it reports 'unknown'
  # or nothing at all (which indicates the command is not supported), it
  # may or may not be systemd, so continue to other checks. If it reports
  # anything else, it is systemd.
  case "$(systemctl is-system-running)" in
    offline) return 1 ;;
    unknown) : ;;
    "") : ;;
    *) return 0 ;;
  esac

  # if pid 1 is systemd, it is systemd
  [ "$(basename "$(readlink /proc/1/exe)" 2> /dev/null)" = "systemd" ] && return 0

  # if systemd is not running, it is not systemd
  pids=$(safe_pidof systemd 2> /dev/null)
  [ -z "${pids}" ] && return 1

  # check if the running systemd processes are not in our namespace
  myns="$(readlink /proc/self/ns/pid 2> /dev/null)"
  for p in ${pids}; do
    ns="$(readlink "/proc/${p}/ns/pid" 2> /dev/null)"

    # if pid of systemd is in our namespace, it is systemd
    [ -n "${myns}" ] && [ "${myns}" = "${ns}" ] && return 0
  done

  # else, it is not systemd
  return 1
}

get_systemd_service_dir() {
  unit_paths="$(systemctl show -p UnitPath | cut -f 2- -d '=' | tr ' ' '\n')"

  if [ -n "${unit_paths}" ]; then
    lib_paths="$(echo "${unit_paths}" | grep -vE '^/(run|etc)' | awk '{line[NR] = $0} END {for (i = NR; i > 0; i--) print line[i]}')"
    etc_paths="$(echo "${unit_paths}" | grep -E '^/etc' | grep -vE '(attached|control)$')"
  else
    lib_paths="/usr/lib/systemd/system /lib/systemd/system /usr/local/lib/systemd/system"
    etc_paths="/etc/systemd/system"
  fi

  for path in ${lib_paths} ${etc_paths}; do
    if [ -d "${path}" ] && [ -w "${path}" ]; then
      echo "${path}"
      return 0
    fi
  done
}

run_install_service_script() {
  if [ -z "${tmpdir}" ]; then
    tmpdir="${TMPDIR:-/tmp}"
  fi

  # shellcheck disable=SC2154
  save_path="${tmpdir}/netdata-service-cmds"
  # shellcheck disable=SC2068
  "${NETDATA_PREFIX}/usr/libexec/netdata/install-service.sh" --save-cmds "${save_path}" ${@}
  service_status=$?

  case ${service_status} in
    0)
      if [ -r "${save_path}" ]; then
        # shellcheck disable=SC1090
        . "${save_path}"
      fi

      if [ -z "${NETDATA_INSTALLER_START_CMD}" ]; then
        if [ -n "${NETDATA_START_CMD}" ]; then
          NETDATA_INSTALLER_START_CMD="${NETDATA_START_CMD}"
        else
          NETDATA_INSTALLER_START_CMD="netdata"
        fi
      fi
      ;;
    1)
      if [ -z "${NETDATA_SERVICE_WARNED_1}" ]; then
        warning "Intenral error encountered while attempting to install or manage Netdata as a system service. This is probably a bug."
        NETDATA_SERVICE_WARNED_1=1
      fi
      ;;
    2)
      if [ -z "${NETDATA_SERVICE_WARNED_2}" ]; then
        warning "Failed to detect system service manager type. Cannot cleanly install or manage Netdata as a system service. If you are running this script in a container, this is expected and can safely be ignored."
        NETDATA_SERVICE_WARNED_2=1
      fi
      ;;
    3)
      if [ -z "${NETDATA_SERVICE_WARNED_3}" ]; then
        warning "Detected an unsupported system service manager. Manual setup will be required to manage Netdata as a system service."
        NETDATA_SERVICE_WARNED_3=1
      fi
      ;;
    4)
      if [ -z "${NETDATA_SERVICE_WARNED_4}" ]; then
        warning "Detected a supported system service manager, but failed to install Netdata as a system service. Usually this is a result of incorrect permissions. Manually running ${NETDATA_PREFIX}/usr/libexec/netdata/install-service.sh may provide more information about the exact issue."
        NETDATA_SERVICE_WARNED_4=1
      fi
      ;;
    5)
      if [ -z "${NETDATA_SERVICE_WARNED_5}" ]; then
        warning "We do not support managing Netdata as a system service on this platform. Manual setup will be required."
        NETDATA_SERVICE_WARNED_5=1
      fi
      ;;
  esac
}

# Whether an installation has left a service, for any service manager.
has_service_file() {
  for file in /etc/systemd/system/netdata.service /usr/lib/systemd/system/netdata.service \
    /lib/systemd/system/netdata.service /usr/local/lib/systemd/system/netdata.service \
    /etc/init.d/netdata /etc/dinit.d/netdata /etc/sv/netdata/run /etc/runit/sv/netdata/run; do
    [ ! -e "${file}" ] || return 0
  done
  return 1
}

install_netdata_service() {
  if [ "${UID}" -eq 0 ]; then
    if [ -x "${NETDATA_PREFIX}/usr/libexec/netdata/install-service.sh" ]; then
      if runs_through_manager; then
        # What ran as a service is enabled or not because somebody wanted that.
        if [ -n "${service_ran}" ]; then run_install_service_script; else run_install_service_script --enable-on-start; fi
        [ "${service_status}" -eq 4 ] || return 0
        # The service of an earlier version would start the Agent without nd-manager, and its plugins without privileges.
        ! has_service_file || fatal "Cannot install the service of Netdata: see the reason above. ${UNFINISHED_INSTALLATION}" I0024
        return 1
      fi
      run_install_service_script && return 0
    else
      warning "Could not find service install script, not installing Netdata as a system service."
    fi
  fi

  return 1
}

install_netdata_tmpfiles() {
  if [ "${UID}" -eq 0 ]; then
    run mkdir -p /usr/lib/tmpfiles.d || return 1
    run install -m 0644 -p "${NETDATA_PREFIX}/usr/lib/netdata/system/systemd/tmpfiles/netdata.conf" /usr/lib/tmpfiles.d/netdata.conf || return 1
    return 0
  else
    return 1
  fi
}

install_netdata_snmp_trap_log_dir() {
  if [ "${UID}" -ne 0 ]; then
    return 0
  fi

  if ! run mkdir -p "${NETDATA_LOG_DIR}/traps"; then
    warning "Failed to create ${NETDATA_LOG_DIR}/traps. SNMP trap jobs using direct journals will fail until it is created manually."
    return 0
  fi
  if ! run chown "${NETDATA_USER}:${NETDATA_GROUP}" "${NETDATA_LOG_DIR}/traps"; then
    warning "Failed to set ownership on ${NETDATA_LOG_DIR}/traps. SNMP trap jobs using direct journals will fail until it is fixed manually."
    return 0
  fi
  if ! run chmod 0755 "${NETDATA_LOG_DIR}/traps"; then
    warning "Failed to set permissions on ${NETDATA_LOG_DIR}/traps. SNMP trap jobs using direct journals will fail until it is fixed manually."
  fi

  return 0
}

install_netdata_dirs() {
  _DIRS_INSTALLED=0
  if install_netdata_tmpfiles && command -v systemd-tmpfiles >/dev/null 2>&1 ; then
    systemd-tmpfiles --create /usr/lib/tmpfiles.d/netdata.conf && _DIRS_INSTALLED=1
  fi

  if [ "${_DIRS_INSTALLED}" -eq 0 ]; then
    for x in "${NETDATA_LIB_DIR}" "${NETDATA_CACHE_DIR}" "${NETDATA_LOG_DIR}"; do
      if [ ! -d "${x}" ]; then
        echo >&2 "Creating directory '${x}'"
        if ! run mkdir -p "${x}"; then
          warning "Failed to create ${x}, it must be created by hand or the Netdata Agent will not be able to be started."
        fi
      fi

      # Applications own descendants, including private files and directories.
      run chown "${NETDATA_USER}:${NETDATA_GROUP}" "${x}"
    done

    run chmod 755 "${NETDATA_LOG_DIR}"

    if [ ! -d "${NETDATA_CLAIMING_DIR}" ]; then
      echo >&2 "Creating directory '${NETDATA_CLAIMING_DIR}'"
      if ! run mkdir -p "${NETDATA_CLAIMING_DIR}"; then
        warning "failed to create ${NETDATA_CLAIMING_DIR}, it will need to be created manually."
      fi
    fi
    run chown "${NETDATA_USER}:${NETDATA_GROUP}" "${NETDATA_CLAIMING_DIR}"
    run chmod 770 "${NETDATA_CLAIMING_DIR}"
  fi

  install_netdata_snmp_trap_log_dir
}

# -----------------------------------------------------------------------------
# stop netdata

# Whether a process has ended and only its number is left, until its parent collects it. The first process of some containers
# never does. While other threads still write to a disk, it has not ended, although its first thread has.
has_ended() { # PID
  grep -qs '^State:.Z' "/proc/$1/status" && ! grep -qsE '^Threads:.([2-9]|[0-9][0-9])' "/proc/$1/status"
}

pidisnetdata() {
  if [ -d /proc/self ]; then
    if [ -z "$1" ] || [ ! -f "/proc/$1/stat" ]; then
      return 1
    fi
    ! has_ended "$1" || return 1
    [ "$(cut -d '(' -f 2 "/proc/$1/stat" | cut -d ')' -f 1)" = "netdata" ] && return 0
    return 1
  fi
  return 0
}

stop_netdata_on_pid() {
  pid="${1}"
  ret=0
  count=0

  pidisnetdata "${pid}" || return 0

  printf >&2 "Stopping netdata on pid %s ..." "${pid}"
  while [ -n "${pid}" ] && [ ${ret} -eq 0 ]; do
    if [ ${count} -gt 24 ]; then
      warning "Cannot stop netdata agent with PID ${pid}."
      return 1
    fi

    count=$((count + 1))

    pidisnetdata "${pid}" || ret=1
    if [ ${ret} -eq 1 ]; then
      break
    fi

    if [ ${count} -lt 12 ]; then
      run kill "${pid}" 2> /dev/null
      ret=$?
    else
      run kill -9 "${pid}" 2> /dev/null
      ret=$?
    fi

    test ${ret} -eq 0 && printf >&2 "." && sleep 5

  done

  echo >&2
  if [ ${ret} -eq 0 ]; then
    warning "Failed to stop netdata agent process with PID ${pid}."
    return 1
  fi

  echo >&2 "netdata on pid ${pid} stopped."
  return 0
}

netdata_pids() {
  myns="$(readlink /proc/self/ns/pid 2> /dev/null)"

  for p in \
    $(cat /var/run/netdata.pid 2> /dev/null) \
    $(cat /var/run/netdata/netdata.pid 2> /dev/null) \
    $(safe_pidof netdata 2> /dev/null); do
    ns="$(readlink "/proc/${p}/ns/pid" 2> /dev/null)"

    if [ -z "${myns}" ] || [ -z "${ns}" ] || [ "${myns}" = "${ns}" ]; then
      pidisnetdata "${p}" && echo "${p}"
    fi
  done
}

stop_all_netdata() {
  stop_success=0

  if [ -x "${NETDATA_PREFIX}/usr/libexec/netdata/install-service.sh" ]; then
    run_install_service_script --cmds-only
  fi

  if [ "${UID}" -eq 0 ]; then

    uname="$(uname 2>/dev/null)"

    # Any of these may fail, but we need to not bail if they do.
    if [ -n "${NETDATA_STOP_CMD}" ]; then
      if ${NETDATA_STOP_CMD}; then
        stop_success=1
      fi
    elif issystemd; then
      if systemctl stop netdata; then
        stop_success=1
      fi
    elif [ "${uname}" = "Darwin" ]; then
      if launchctl stop netdata; then
        stop_success=1
      fi
    elif [ "${uname}" = "FreeBSD" ]; then
      if /etc/rc.d/netdata stop; then
        stop_success=1
      fi
    else
      if service netdata stop; then
        stop_success=1
      fi
    fi
  fi

  if [ "${stop_success}" = "1" ]; then
    sleep 30

    if [ -n "$(netdata_pids)" ]; then
      stop_success=0
    fi
  fi

  if [ "$stop_success" = "0" ]; then
    if [ -n "$(netdata_pids)" ] && [ -n "$(command -v netdatacli)" ]; then
      for p in /tmp/netdata-ipc /run/netdata/netdata.pipe /var/run/netdata/netdata.pipe /tmp/netdata/netdata.pipe; do
        if [ -f "${p}" ]; then
          NETDATA_PIPENAME="${p}" netdatacli shutdown-agent && break
        fi
      done

      sleep 30
    fi

    for p in $(netdata_pids); do
      # shellcheck disable=SC2086
      stop_netdata_on_pid ${p}
    done
  fi
}

# -----------------------------------------------------------------------------
# Rust toolchain

required_rust_version() {
  grep '^rust-version' "${NETDATA_SOURCE_DIR}/src/crates/Cargo.toml" 2>/dev/null | head -n 1 | sed -e 's/.*"\([0-9.]*\)".*/\1/'
}

# Succeeds when version ${2} >= version ${1}; components compared
# numerically, missing components count as 0. Twin of the check in
# packaging/installer/install-required-packages.sh (which is also used
# standalone and cannot source this file).
version_covers() {
  _vc_i=1
  while [ "${_vc_i}" -le 3 ]; do
    _vc_r="$(echo "${1}." | cut -d . -f "${_vc_i}" | sed -e 's/[^0-9].*//')"
    _vc_a="$(echo "${2}." | cut -d . -f "${_vc_i}" | sed -e 's/[^0-9].*//')"
    [ "${_vc_a:-0}" -gt "${_vc_r:-0}" ] && return 0
    [ "${_vc_a:-0}" -lt "${_vc_r:-0}" ] && return 1
    _vc_i=$((_vc_i + 1))
  done
  return 0
}

rust_covers_required_version() {
  # Sourcing /etc/profile in the installer ran path_helper, which may have reset PATH
  # and hidden the toolchain; probe the locations Corrosion's FindRust
  # considers, plus Homebrew's Apple Silicon prefix. Validate the rustc
  # that ships next to the selected cargo, so a mixed installation cannot
  # pass the check with a different compiler. systemd gives the updater no HOME.
  cargo_cmd="$(PATH="${HOME:-/root}/.cargo/bin:/opt/homebrew/bin:${PATH}" command -v cargo 2>/dev/null)"
  [ -n "${cargo_cmd}" ] || return 1
  rustc_cmd="${cargo_cmd%/*}/rustc"
  [ -x "${rustc_cmd}" ] || return 1
  rust_version_min="$(required_rust_version)"
  if [ -n "${rust_version_min}" ]; then
    rust_version_have="$("${rustc_cmd}" --version 2>/dev/null | cut -d ' ' -f 2)"
    [ -z "${rust_version_have}" ] && return 1
    version_covers "${rust_version_min}" "${rust_version_have}" || return 1
  fi
  # Make the approved toolchain visible to CMake/Corrosion as well.
  export PATH="${cargo_cmd%/*}:${PATH}"
}

# -----------------------------------------------------------------------------
# nd-manager

# After the files of the installation were replaced.
UNFINISHED_INSTALLATION="The installation is not complete: the new files are there, but the plugins get no privileges, and Netdata may not start with the system. Remove the cause, then run the installer again."

# Whether nd-manager runs the Agent of this installation from source, and gives the plugins their privileges. Otherwise
# their files have setuid bits and capabilities.
runs_through_manager() {
  [ "$(uname -s)" = "Linux" ] && [ "$(id -u)" -eq 0 ] || return 1
  # Releases have other ways to install and start it.
  [ -z "${STAGE_DIR}" ] && [ "${IS_NETDATA_STATIC_BINARY}" != "yes" ] || return 1
  major_version="$(sed -n '1s/^v*\([0-9][0-9]*\)\..*/\1/p' "${NETDATA_SOURCE_DIR}/packaging/version" 2> /dev/null)"
  [ "${major_version:-0}" -ge 3 ]
}

# Says what would keep nd-manager from working, before anything is built or changed.
check_for_manager() {
  if [ -e /usr/sbin/nd-manager ]; then
    fatal "Netdata is already installed on this system by a package, or by the archive for systems without packages. nd-manager runs and updates it. Remove that installation first, for example with 'kickstart.sh --uninstall'. Then install from source." I0019
  fi

  if ! rust_covers_required_version; then
    fatal "Netdata version 3 and later need Rust $(required_rust_version) or later to build nd-manager, which runs the Netdata Agent. This system has ${rust_version_have:+only }${rust_version_have:-no usable cargo and rustc}. Install it for the user root with rustup (https://rustup.rs), or from your distribution if that has this version. Then run the installer again." I0020
  fi
  progress "Found Rust toolchain (${rustc_cmd}), nd-manager will be built with it."

  case "${NETDATA_PREFIX}" in
    '' | /*) ;;
    *) fatal "The installation directory '${NETDATA_PREFIX}' is a relative path. Use --install-prefix with an absolute path." I0025 ;;
  esac
  put_right="$(directories_put_right)"
  for path in /usr/sbin /usr/libexec/netdata/plugins.d /usr/lib/netdata/nd-manager; do
    others_can_change "${NETDATA_PREFIX}${path}"
    case $? in
      0)
        solution="Use another --install-prefix"
        # /tmp must stay as it is.
        [ -n "${is_for_all}" ] || solution="${solution}, or give '${changeable}' to root and take the write permission from all others"
        fatal "Users other than root can change '${changeable}', and with that the programs of Netdata in '${NETDATA_PREFIX}${path}'. nd-manager runs programs with privileges and does not start any from there. ${solution}." I0021
        ;;
      2) fatal "Cannot find out whether users other than root can change '${changeable}', because 'ls -ldn' or 'readlink' gives no usable answer for it. nd-manager only runs programs that nobody else can change, so nothing was installed." I0021 ;;
    esac
  done

  changeable="$(programs_of_others | head -n 1)"
  if [ -n "${changeable}" ]; then
    fatal "Users other than root can change '${changeable}'. nd-manager would run programs from there with privileges. Find out where it comes from. Then delete it, or give it to root and take the write permission from all others. Then run the installer again. Netdata was not changed." I0021
  fi

  if [ "${ENABLE_FREEIPMI:-0}" -eq 1 ]; then
    warning "--enable-plugin-freeipmi has no effect: from version 3 on, ipmi.plugin takes the place of freeipmi.plugin on Linux."
  fi
  ENABLE_FREEIPMI=0
}

# Whether users other than root can change what this absolute path leads to: 0 if they can, 1 if not, 2 if nothing tells.
# nd-manager decides in the same way (trusted_path in src/crates/nd-manager/src/start.rs), but only when it starts. Each part
# counts before a link is followed, because a link must be in a directory of root's as much as what it leads to. What does
# not exist yet will belong to root, unless others can make it first. 'changeable' is the part that decided.
others_can_change() {
  is_for_all=
  changeable=/
  left="${1}"
  real=
  links=0
  while true; do
    # GNU, BusyBox and FreeBSD agree about this, but not about 'stat'.
    entry="$(LC_ALL=C ls -ldn "${changeable}" 2> /dev/null)" || return 2
    read -r mode _ owner group _ << ENTRY
${entry}
ENTRY
    case "${owner}" in '' | *[!0-9]*) return 2 ;; esac
    [ "${owner}" -eq 0 ] || return 0
    can_change=
    case "${mode}" in
      # The mode of a link means nothing. In a sticky directory, others cannot replace what belongs to root.
      l* | d????????[tT]*) ;;
      # The bit of the group also tells of an access list that lets others write.
      ?????w* | ????????w*) can_change=1 ;;
    esac
    case "${mode}" in
      l*)
        links=$((links + 1))
        [ ${links} -le 40 ] || return 2
        target="$(readlink "${changeable}")" || return 2
        case "${target}" in /*) real= ;; esac
        left="${target}/${left}"
        ;;
      *)
        [ -z "${can_change}" ] || is_put_right "${changeable}" || return 0
        real="${changeable%/}"
        ;;
    esac

    while true; do
      left="${left#"${left%%[!/]*}"}"
      part="${left%%/*}"
      left="${left#"${part}"}"
      case "${part}" in
        '') return 1 ;;
        .) ;;
        ..) real="${real%/*}" ;;
        *) break ;;
      esac
    done
    changeable="${real}/${part}"
    if [ ! -e "${changeable}" ] && [ ! -L "${changeable}" ]; then
      case "$(LC_ALL=C ls -ldn "${real:-/}" 2> /dev/null)" in
        d????w???[tT]* | d???????w[tT]*)
          changeable="${real:-/}"
          is_for_all=1
          return 0
          ;;
      esac
      return 1
    fi
  done
}

# What set_manager_permissions would give to root although somebody else has written it, or still can.
programs_of_others() {
  find "${NETDATA_PREFIX}/usr/libexec/netdata" "${NETDATA_PREFIX}/usr/lib/netdata" \
    \( ! -user 0 -o ! -type l \( -perm -0002 -o -perm -0020 ! -group 0 \) \) -print 2> /dev/null
}

# The directories, without links in their paths, whose mode set_manager_permissions corrects.
directories_put_right() {
  for dir in $(directories_of_prefix); do
    (cd "${NETDATA_PREFIX}${dir#.}" 2> /dev/null && pwd -P)
  done
  for dir in /usr/libexec/netdata /usr/libexec/netdata/plugins.d /usr/lib/netdata /usr/lib/netdata/nd-manager; do
    # It does not follow these.
    [ -L "${NETDATA_PREFIX}${dir}" ] || (cd "${NETDATA_PREFIX}${dir}" 2> /dev/null && pwd -P)
  done
}

# Only root can have put something there so far, although the mode is not right yet.
is_put_right() { # DIRECTORY, with 'mode' and 'group'
  [ "${group}" = 0 ] || return 1
  case "${mode}" in
    # The last one is an access list.
    ????????w* | ??????????+*) return 1 ;;
  esac
  case "
${put_right}
" in
    *"
${1}
"*) return 0 ;;
  esac
  return 1
}

# Below the prefix, which is '.' here. Any other prefix than */netdata can be a directory of the system.
directories_of_prefix() {
  case "${NETDATA_PREFIX}" in
    */netdata) echo . /etc /usr /usr/lib /usr/libexec /usr/sbin /usr/share /var /var/cache /var/lib /var/log ;;
  esac
}

# Says what would keep nd-manager from running the Agent as this user, before anything is built or changed. The installer
# creates the usual user.
check_user_for_manager() {
  user_id="$(id -u "${1}" 2> /dev/null)"
  case "${1}" in
    *[!0-9]*) ;;
    # Some versions of 'id' also take a number.
    *) [ "$(id -u -n "${1}" 2> /dev/null)" = "${1}" ] || user_id= ;;
  esac
  if [ -z "${user_id}" ]; then
    [ "${1}" != netdata ] || return 0
    problem="does not exist"
  elif [ "${user_id}" -eq 0 ] || [ "$(id -g "${1}")" -eq 0 ]; then
    problem="has the privileges of root"
  else
    return 0
  fi
  trap - EXIT
  fatal "The user '${1}' ${problem}. From version 3 on, nd-manager runs the Netdata Agent, and only as an existing user without the privileges of root. '${NETDATA_PREFIX}/etc/netdata/netdata.conf' names this user: in the section [global], change 'run as user' to 'netdata' or to another such user, or delete that line. Then run the installer again. Netdata was not changed." I0023
}

# No file gets setuid bits or capabilities, and those of earlier installations are taken away. nd-manager refuses programs
# that users other than root can change, also through a directory above them.
set_manager_permissions() {
  libexec_dir="${NETDATA_PREFIX}/usr/libexec/netdata"
  lib_dir="${NETDATA_PREFIX}/usr/lib/netdata"

  # From an earlier installation. go.d.plugin and ipmi.plugin have taken their place, and go.d.plugin leaves the work to the
  # first two as long as they are there.
  for plugin in cups systemd-units freeipmi; do
    run rm -f "${libexec_dir}/plugins.d/${plugin}.plugin"
  done

  # A change of the owner also takes the capabilities from a file.
  run chown -R -h root:root "${libexec_dir}" "${lib_dir}" || return 1
  run chmod -R go-w "${lib_dir}" || return 1
  run find "${libexec_dir}" -type d -exec chmod 0755 {} \; || return 1
  run find "${libexec_dir}" -type f -exec chmod 0644 {} \; || return 1
  run find "${libexec_dir}" -type f -name \*.sh -exec chmod 0755 {} \; || return 1
  run find "${libexec_dir}" -type f -name \*plugin -exec chown "root:${NETDATA_GROUP}" {} \; || return 1
  run find "${libexec_dir}" -type f -name \*plugin -exec chmod 0750 {} \; || return 1
  # The programs whose names do not end in 'plugin' or '.sh'.
  for helper in apps-jvm-reader cgroup-name cgroup-network cgroup-network-helper.sh local-listeners ndsudo \
    netdata-otelcol snmp-trap-profile-gen; do
    if [ -f "${libexec_dir}/plugins.d/${helper}" ]; then
      run chown "root:${NETDATA_GROUP}" "${libexec_dir}/plugins.d/${helper}" || return 1
      run chmod 0750 "${libexec_dir}/plugins.d/${helper}" || return 1
    fi
  done
  run chmod 0755 "${libexec_dir}/nd-manager" || return 1

  # Earlier installers made them with the umask of the build.
  for dir in $(directories_of_prefix); do
    if [ -d "${NETDATA_PREFIX}${dir#.}" ]; then
      run chown root:root "${NETDATA_PREFIX}${dir#.}" || return 1
      run chmod go-w "${NETDATA_PREFIX}${dir#.}" || return 1
    fi
  done
}

# Starts and stops nd-manager where no service manager does.
manager_script() {
  echo "${NETDATA_PREFIX}/usr/lib/netdata/system/initd/init.d/netdata"
}

# Not with 'pidof' or 'ps', because not every system has them, or with these options.
pids_named() {
  for p in /proc/[0-9]*; do
    [ "$(cat "${p}/comm" 2> /dev/null)" = "${1}" ] || continue
    state=Z
    threads=1
    owner=
    inner=unknown
    while read -r key value rest; do
      case "${key}" in
        State:) state="${value}" ;;
        Threads:) threads="${value}" ;;
        Uid:) owner="${value}" ;;
        NSpid:) inner="${rest}" ;;
      esac
    done << STATUS
$(cat "${p}/status" 2> /dev/null)
STATUS
    # As in has_ended.
    [ "${state}" != Z ] || [ "${threads}" -gt 1 ] || continue
    # Anybody can give a program this name, but only that of root is in the way.
    [ "${1}" != nd-manager ] || [ "${owner}" = 0 ] || continue
    # Linux 4.1 is the first one that says this. In a container, even root cannot always read the link.
    if [ "${inner}" = unknown ]; then
      inner="$(readlink "${p}/ns/pid" 2> /dev/null)"
      [ "${inner}" != "$(readlink /proc/self/ns/pid 2> /dev/null)" ] || inner=
    fi
    # Those in containers of this system have a second number.
    [ -n "${inner}" ] || echo "${p#/proc/}"
  done
}

manager_pids() {
  pids_named nd-manager
}

agent_pids() {
  pids_named netdata
}

# Before the files of the service are replaced, because the new ones do not know how to stop an earlier Agent.
stop_before_manager() {
  NETDATA_STOP_CMD=
  run_install_service_script --cmds-only
  # runit gives up after 7 seconds otherwise.
  export SVWAIT=185
  service_ran=
  case "${NETDATA_STOP_CMD}" in
    dinitctl\ *) ! dinitctl is-started netdata > /dev/null 2>&1 || service_ran=1 ;;
  esac

  if [ -z "$(manager_pids)$(agent_pids)" ]; then
    # The service manager can still count it as started, for example after a crash, or start it again at any time.
    # shellcheck disable=SC2086
    [ -z "${NETDATA_STOP_CMD}" ] || ${NETDATA_STOP_CMD} > /dev/null 2>&1 < /dev/null
    return 0
  fi
  progress "Stopping the running netdata"

  # shellcheck disable=SC2086
  [ -z "${NETDATA_STOP_CMD}" ] || run ${NETDATA_STOP_CMD}
  # Somebody can have started it without the service. Its script waits until the Agent has saved its database.
  [ -z "$(manager_pids)" ] || run "$(manager_script)" stop

  # Some service managers do not wait, and an Agent can run without a service.
  for p in $(agent_pids); do
    stop_netdata_on_pid "${p}"
  done
  waited=0
  while [ -n "$(manager_pids)$(agent_pids)" ]; do
    if [ ${waited} -ge 30 ]; then
      warning "Cannot stop the running netdata."
      return 1
    fi
    waited=$((waited + 1))
    sleep 1
  done
}

start_through_manager() {
  progress "Starting netdata"
  waited=0
  case "${NETDATA_START_CMD}" in
    # Nothing runs any more, but it keeps a crashed service as started, and would do nothing.
    rc-service\ *) rc-service --quiet netdata zap ;;
    # runsvdir looks for new services every five seconds.
    sv\ *)
      while [ ${waited} -lt 15 ] && ! sv status netdata > /dev/null 2>&1; do
        waited=$((waited + 1))
        sleep 1
      done
      ;;
  esac
  # shellcheck disable=SC2086
  run ${NETDATA_START_CMD} || return 1
  # That can have enabled the service. The installer tells how to start it from now on.
  case "${NETDATA_START_CMD}" in
    ln\ -s\ *) NETDATA_START_CMD="sv start netdata" ;;
    dinitctl\ enable\ *) NETDATA_START_CMD="dinitctl start netdata" ;;
  esac

  # systemd has waited until the Agent runs, but others have not.
  waited=0
  while [ ${waited} -lt 60 ]; do
    if [ -n "$(manager_pids)" ] && "${NETDATA_PREFIX}/usr/sbin/netdatacli" ping > /dev/null 2>&1; then
      return 0
    fi
    waited=$((waited + 1))
    sleep 1
  done
  # Reading a large database takes longer.
  [ -n "$(manager_pids)" ] && [ -n "$(agent_pids)" ]
}

# -----------------------------------------------------------------------------
# restart netdata

restart_netdata() {
  netdata="${1}"
  shift

  started=0

  progress "Restarting netdata instance"

  if [ -x "${NETDATA_PREFIX}/usr/libexec/netdata/install-service.sh" ]; then
    run_install_service_script --cmds-only
  fi

  if [ -z "${NETDATA_INSTALLER_START_CMD}" ]; then
    if [ -n "${NETDATA_START_CMD}" ]; then
      NETDATA_INSTALLER_START_CMD="${NETDATA_START_CMD}"
    else
      NETDATA_INSTALLER_START_CMD="${netdata}"
    fi
  fi

  if [ "${UID}" -eq 0 ]; then
    echo >&2
    echo >&2 "Stopping all netdata threads"
    run stop_all_netdata

    echo >&2 "Starting netdata using command '${NETDATA_INSTALLER_START_CMD}'"
    # shellcheck disable=SC2086
    run ${NETDATA_INSTALLER_START_CMD} && started=1

    if [ ${started} -eq 1 ] && sleep 5 && [ -z "$(netdata_pids)" ]; then
      echo >&2 "Ooops! it seems netdata is not started."
      started=0
    fi

    if [ ${started} -eq 0 ]; then
      echo >&2 "Attempting another netdata start using command '${NETDATA_INSTALLER_START_CMD}'"
      # shellcheck disable=SC2086
      run ${NETDATA_INSTALLER_START_CMD} && started=1
    fi

    if [ ${started} -eq 1 ] && sleep 5 && [ -z "$(netdata_pids)" ]; then
      echo >&2 "Hm... it seems netdata is still not started."
      started=0
    fi
  fi


  if [ ${started} -eq 0 ]; then
    # still not started... another forced attempt, just run the binary
    warning "Netdata service still not started, attempting another forced restart by running '${netdata} ${*}'"
    run stop_all_netdata
    run "${netdata}" "${@}"
    return $?
  fi

  return 0
}

# -----------------------------------------------------------------------------
# install netdata logrotate

install_netdata_logrotate() {
  src="${NETDATA_PREFIX}/usr/lib/netdata/system/logrotate/netdata"

  if [ "${UID}" -eq 0 ]; then
    if [ -d /etc/logrotate.d ]; then
      if [ ! -f /etc/logrotate.d/netdata ]; then
        run cp "${src}" /etc/logrotate.d/netdata
      fi

      if [ -f /etc/logrotate.d/netdata ]; then
        run chmod 644 /etc/logrotate.d/netdata
      fi

      return 0
    fi
  fi

  return 1
}

# -----------------------------------------------------------------------------
# install netdata journald configuration

install_netdata_journald_conf() {
  src="${NETDATA_PREFIX}/usr/lib/netdata/system/systemd/journald@netdata.conf"

  [ ! -d /usr/lib/systemd/ ] && return 0
  [ "${UID}" -ne 0 ] && return 1

  if [ ! -d /usr/lib/systemd/journald@netdata.conf.d/ ]; then
    run mkdir /usr/lib/systemd/journald@netdata.conf.d/
  fi

  run cp "${src}" /usr/lib/systemd/journald@netdata.conf.d/netdata.conf

  if [ -f /usr/lib/systemd/journald@netdata.conf.d/netdata.conf ]; then
    run chmod 644 /usr/lib/systemd/journald@netdata.conf.d/netdata.conf
  fi

  return 0
}

# -----------------------------------------------------------------------------
# create netdata.conf

create_netdata_conf() {
  path="${1}"
  url="${2}"

  if [ -s "${path}" ]; then
    return 0
  fi

  if [ -n "$url" ]; then
    echo >&2 "Downloading default configuration from netdata..."
    sleep 5

    # remove a possibly obsolete configuration file
    [ -f "${path}.new" ] && rm "${path}.new"

    # disable a proxy to get data from the local netdata
    export http_proxy=
    export https_proxy=

    check_for_curl

    if [ -n "${curl}" ]; then
      run "${curl}" -sSL --connect-timeout 10 --retry 3 "${url}" > "${path}.new"
    elif command -v wget 1> /dev/null 2>&1; then
      run wget -T 15 -O - "${url}" > "${path}.new"
    fi

    if [ -s "${path}.new" ]; then
      run mv "${path}.new" "${path}"
      run_ok "New configuration saved for you to edit at ${path}"
    else
      [ -f "${path}.new" ] && rm "${path}.new"
      run_failed "Cannot download configuration from netdata daemon using url '${url}'"
      url=''
    fi
  fi

  if [ -z "$url" ]; then
    cat << EOF > "${path}"
# netdata can generate its own config which is available at 'http://<IP>:19999/netdata.conf'
# You can download it using:
#    curl -o ${path} http://localhost:19999/netdata.conf
# or
#    wget -O ${path} http://localhost:19999/netdata.conf
EOF
  fi

}

# -----------------------------------------------------------------------------
# user handling functions

create_netdata_accounts() {
  NETDATA_WANTED_GROUPS="docker ceph I2C"

  if [ -d "/etc/pve" ]; then
    NETDATA_WANTED_GROUPS="${NETDATA_WANTED_GROUPS} www-data"
  fi
  if [ -e "/dev/nvidiactl" ]; then
    NETDATA_WANTED_GROUPS="${NETDATA_WANTED_GROUPS} video"
  fi

  if command -v systemd-sysusers >/dev/null 2>&1; then
    install -m 644 -o root -g root "${NETDATA_PREFIX}/usr/lib/netdata/system/systemd/sysusers/netdata.conf" /usr/lib/sysusers.d/netdata.conf
    systemd-sysusers /usr/lib/sysusers.d/netdata.conf
  else
    portable_add_group netdata || :
    portable_add_user netdata "${NETDATA_PREFIX}/var/lib/netdata" || :
  fi

  for g in ${NETDATA_WANTED_GROUPS}; do
    # shellcheck disable=SC2086
    portable_add_user_to_group ${g} netdata && NETDATA_ADDED_TO_GROUPS="${NETDATA_ADDED_TO_GROUPS:-} ${g}"
  done
}

portable_add_user() {
  username="${1}"
  homedir="${2}"

  [ -z "${homedir}" ] && homedir="/tmp"

  # Check if user exists
  if command -v getent > /dev/null 2>&1; then
    if getent passwd "${username}" > /dev/null 2>&1; then
        echo >&2 "User '${username}' already exists."
        return 0
    fi
  elif command -v dscl > /dev/null 2>&1; then
    if dscl . read /Users/"${username}" >/dev/null 2>&1; then
      echo >&2 "User '${username}' already exists."
      return 0
    fi
  else
    if cut -d ':' -f 1 < /etc/passwd | grep "^${username}$" 1> /dev/null 2>&1; then
        echo >&2 "User '${username}' already exists."
        return 0
    fi
  fi

  echo >&2 "Adding ${username} user account with home ${homedir} ..."

  nologin="$(command -v nologin || echo '/bin/false')"

  if command -v useradd 1> /dev/null 2>&1; then
    run useradd -r -g "${username}" -c "${username}" -s "${nologin}" --no-create-home -d "${homedir}" "${username}" && return 0
  elif command -v pw 1> /dev/null 2>&1; then
    run pw useradd "${username}" -d "${homedir}" -g "${username}" -s "${nologin}" && return 0
  elif command -v adduser 1> /dev/null 2>&1; then
    run adduser -h "${homedir}" -s "${nologin}" -D -G "${username}" "${username}" && return 0
  elif command -v sysadminctl 1> /dev/null 2>&1; then
    gid=$(dscl . read /Groups/"${username}" 2>/dev/null | grep PrimaryGroupID | grep -Eo "[0-9]+")
    if run sysadminctl -addUser "${username}" -shell /usr/bin/false -home /var/empty -GID "$gid"; then
      # FIXME: I think the proper solution is to create a role account:
      # -roleAccount + name starting with _ and UID in 200-400 range.
      run dscl . create /Users/"${username}" IsHidden 1
      return 0
    fi
  elif command -v synouser 1> /dev/null 2>&1; then
    run synouser -add "${username}" "" "netdata agent" 0 "" 0 && return 0
  fi

  warning "Failed to add ${username} user account!"

  return 1
}

portable_add_group() {
  groupname="${1}"

  # Check if group exist
  if get_group "${groupname}" > /dev/null 2>&1; then
    echo >&2 "Group '${groupname}' already exists."
    return 0
  fi

  echo >&2 "Adding ${groupname} user group ..."

  # Linux
  if command -v groupadd 1> /dev/null 2>&1; then
    run groupadd -r "${groupname}" && return 0
  elif command -v pw 1> /dev/null 2>&1; then
    run pw groupadd "${groupname}" && return 0
  elif command -v addgroup 1> /dev/null 2>&1; then
    run addgroup "${groupname}" && return 0
  elif command -v dseditgroup 1> /dev/null 2>&1; then
    dseditgroup -o create "${groupname}" && return 0
  elif command -v synogroup 1> /dev/null 2>&1; then
    run synogroup --add "${groupname}" && return 0
  fi

  warning >&2 "Failed to add ${groupname} user group !"
  return 1
}

portable_add_user_to_group() {
  groupname="${1}"
  username="${2}"

  # Check if group exist
  if ! get_group "${groupname}" > /dev/null 2>&1; then
    echo >&2 "Group '${groupname}' does not exist."
    # Don’t treat this as a failure, if the group does not exist we should not be trying to add the user to it.
    return 0
  fi

  # Check if user is in group
  if get_group "${groupname}" | cut -d ':' -f 4 | grep -wq "${username}"; then
    # username is already there
    echo >&2 "User '${username}' is already in group '${groupname}'."
    return 0
  else
    # username is not in group
    echo >&2 "Adding ${username} user to the ${groupname} group ..."

    # Linux
    if command -v usermod 1> /dev/null 2>&1; then
      run usermod -a -G "${groupname}" "${username}" && return 0
    elif command -v pw 1> /dev/null 2>&1; then
      run pw groupmod "${groupname}" -m "${username}" && return 0
    elif command -v addgroup 1> /dev/null 2>&1; then
      run addgroup "${username}" "${groupname}" && return 0
    elif command -v dseditgroup 1> /dev/null 2>&1; then
      dseditgroup -u "${username}" "${groupname}" && return 0
    elif command -v synogroup 1> /dev/null 2>&1; then
      # Get current members of the group
      current_members_list=$(synogroup --get "${groupname}" | grep '^[0-9]')
      current_members=$(echo "${current_members_list}" | grep -oP '\[\K[^\]]+' | tr '\n' ' ' | sed 's/ $//')

      # Append username to the list
      if [ -n "$current_members" ]; then
        new_members="${current_members} ${username}"
      else
        new_members="${username}"
      fi

      # Set the member list
      # shellcheck disable=SC2086
      run synogroup --member "${groupname}" ${new_members} && return 0
    fi

    warning >&2 "Failed to add user ${username} to group ${groupname}!"
    return 1
  fi
}

safe_sha256sum() {
  # Within the context of the installer, we only use -c option that is common between the two commands
  # We will have to reconsider if we start non-common options
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$@"
  elif command -v shasum > /dev/null 2>&1; then
    shasum -a 256 "$@"
  else
    fatal "I could not find a suitable checksum binary to use" "L0001"
  fi
}

_get_scheduler_type() {
  if _get_intervaldir > /dev/null ; then
    echo 'interval'
  elif issystemd ; then
    echo 'systemd'
  elif [ -d /etc/cron.d ] ; then
    echo 'crontab'
  else
    echo 'none'
  fi
}

_get_intervaldir() {
  if [ -d /etc/cron.daily ]; then
    echo /etc/cron.daily
  elif [ -d /etc/periodic/daily ]; then
    echo /etc/periodic/daily
  else
    return 1
  fi

  return 0
}

install_netdata_updater() {
  if [ "${INSTALLER_DIR}" ] && [ -f "${INSTALLER_DIR}/packaging/installer/netdata-updater.sh" ]; then
    cat "${INSTALLER_DIR}/packaging/installer/netdata-updater.sh" > "${NETDATA_PREFIX}/usr/libexec/netdata/netdata-updater.sh" || return 1
  fi

  if [ "${NETDATA_SOURCE_DIR}" ] && [ -f "${NETDATA_SOURCE_DIR}/packaging/installer/netdata-updater.sh" ]; then
    cat "${NETDATA_SOURCE_DIR}/packaging/installer/netdata-updater.sh" > "${NETDATA_PREFIX}/usr/libexec/netdata/netdata-updater.sh" || return 1
  fi

  # these files are installed by cmake
  libsysdir="${NETDATA_PREFIX}/usr/lib/netdata/system/systemd/"
  if [ -d "${libsysdir}" ] && issystemd && [ -n "$(get_systemd_service_dir)" ]; then
    cat "${libsysdir}/netdata-updater.timer" > "$(get_systemd_service_dir)/netdata-updater.timer"
    cat "${libsysdir}/netdata-updater.service" > "$(get_systemd_service_dir)/netdata-updater.service"
  fi

  sed -i -e "s|THIS_SHOULD_BE_REPLACED_BY_INSTALLER_SCRIPT|${NETDATA_USER_CONFIG_DIR}/.environment|" "${NETDATA_PREFIX}/usr/libexec/netdata/netdata-updater.sh" || return 1

  chmod 0755 "${NETDATA_PREFIX}/usr/libexec/netdata/netdata-updater.sh"
  echo >&2 "Update script is located at ${TPUT_GREEN}${TPUT_BOLD}${NETDATA_PREFIX}/usr/libexec/netdata/netdata-updater.sh${TPUT_RESET}"
  echo >&2

  return 0
}

set_netdata_updater_channel() {
  sed -i -e "s/^RELEASE_CHANNEL=.*/RELEASE_CHANNEL=\"${RELEASE_CHANNEL}\"/" "${NETDATA_USER_CONFIG_DIR}/.environment"
}
