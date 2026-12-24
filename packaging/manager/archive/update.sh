# The part of netdata-updater.sh for systems where nd-manager came with the archive.
#
# A mirror, or whoever is between it and this system, can send anything. So nothing that is downloaded matters before the
# installed nd-manager has found the signature of the list right, and all else is compared with this list.

@VERSIONS@

list=/usr/share/netdata-manager/installed

has() { command -v "$1" > /dev/null 2>&1; }
field() { sed -n "s/^$1 //p" "${list}" 2> /dev/null | head -n 1; }

# Where nd-manager looks for releases of the Agent. Without a setting, that is where this version came from.
channel() {
  configured=$(awk '$1 == "channel:" { gsub(/["\047]/, "", $2); print $2; exit }' /etc/netdata-manager/config.yaml 2> /dev/null)
  case "${configured}:$(field version)" in
    stable:* | nightly:*) echo "${configured}" ;;
    *-nightly) echo nightly ;;
    *) echo stable ;;
  esac
}

print() { # URL
  case "$1" in
    file://*) cat "${1#file://}" ;;
    *)
      if has curl; then
        curl --fail --silent --show-error --location --connect-timeout 30 --speed-limit 100 --speed-time 60 "$1"
      elif has wget; then
        wget -q -T 60 -O - "$1"
      else
        fail "this needs curl or wget"
      fi
      ;;
  esac
}

download() { # NAME MOST_BYTES
  for attempt in 1 2 3; do
    [ "${attempt}" = 1 ] || sleep 5
    # What comes after that many bytes would only fill the disk.
    print "${source}/$1" | head -c "$2" > "${work}/$1"
    [ ! -s "${work}/$1" ] || return 0
  done
  fail "cannot download ${source}/$1"
}

listed() { # NAME: its size and checksum
  awk -v name="$1" '$1 == name { print $2, $3; exit }' "${work}/Manifest"
}

download_listed() { # NAME
  # shellcheck disable=SC2046
  set -- "$1" $(listed "$1")
  case "$#:${2:-}" in
    3:*[!0-9]*) ;;
    3:*)
      download "$1" "$2"
      [ "$(wc -c < "${work}/$1")" -eq "$2" ] && [ "$(sha256sum < "${work}/$1" | cut -d ' ' -f 1)" = "$3" ] && return
      fail "${source}/$1 is damaged, or it changed during the download"
      ;;
  esac
  fail "the list of ${source} does not have $1"
}

update() {
  installed=$(field version)
  arch=$(field arch)
  [ -n "${installed}" ] && [ -n "${arch}" ] || fail "${list} is missing: install the archive again"
  source=${NETDATA_ARTIFACT_URL_PREFIX:-https://artifacts.netdata.cloud/$(channel)/latest}
  source=${source%/}

  work=$(mktemp -d) || exit 1
  trap 'rm -rf "${work}"' EXIT
  trap 'exit 1' HUP INT TERM

  download Manifest 1000000
  download Manifest.sig 10000
  /usr/sbin/nd-manager verify-file "${work}/Manifest" "${work}/Manifest.sig" ||
    fail "the list of ${source} has no valid signature, so nothing was installed"
  download_listed Version
  version=$(cat "${work}/Version")
  [ "$(key "${version}")" != "$(key '')" ] || fail "${source} has the version '${version}', which this does not know"

  # The signature does not say for which channel the list is.
  case "$(channel):${version}" in
    stable:*-nightly) fail "${source} has the nightly ${version}, and this system follows 'stable'. To change that: 'channel: nightly' in /etc/netdata-manager/config.yaml" ;;
  esac

  if is_newer "${installed}" "${version}"; then
    # Somebody could show an old list again, which has a signature too.
    say "nd-manager ${installed} is newer than ${version} in ${source}"
    return
  elif ! is_newer "${version}" "${installed}"; then
    # Who did not want a restart gets none from here either.
    case "$(field state)" in
      complete | not-restarted)
        say "nd-manager ${installed} is up to date"
        return
        ;;
    esac
  fi
  major=${version#v}
  accept "${major%%.*}" "run the archive of that version yourself"

  name=netdata-${arch}-${version}.gz.run
  [ -n "$(listed "${name}")" ] || name=netdata-${arch}-latest.gz.run
  download_listed "${name}"
  say "installing nd-manager ${version}"
  TMPDIR=${work} sh "${work}/${name}" --accept || fail "cannot install nd-manager ${version}"
}
