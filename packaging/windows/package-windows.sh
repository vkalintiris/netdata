#!/bin/bash

repo_root="$(dirname "$(dirname "$(cd "$(dirname "${BASH_SOURCE[0]}")" > /dev/null && pwd -P)")")"

# shellcheck source=./win-build-dir.sh disable=SC1091
. "${repo_root}/packaging/windows/win-build-dir.sh"

set -eu -o pipefail

# The Rust agent needs nothing of MSYS2, and CMake wrote this file when it is built.
rust_agent=
# shellcheck disable=SC2154  # build is assigned by win-build-dir.sh
if [ -f "${build}/rust-programs.ps1" ]; then
    rust_agent=1
    # Nothing of a C agent that was packaged here before, whose whole MSYS2 would be shipped.
    rm -rf /opt/netdata
fi

# Regenerate keys everytime there is an update
if [ -d /opt/netdata/etc/pki/ ]; then
    rm -rf /opt/netdata/etc/pki/
fi

# Remove previous installation of msys2 script
if [ -f /opt/netdata/usr/bin/bashbug ]; then
    rm -rf /opt/netdata/usr/bin/bashbug
fi

# Drop the MSYS DLLs a previous run staged, so a DLL the current base and pins no longer provide is neither shipped
# nor counted by check_msys_dll_imports. cmake --install and the base copy below put back the current ones.
rm -f /opt/netdata/usr/bin/msys-*.dll

${GITHUB_ACTIONS+echo "::group::Installing"}
# shellcheck disable=SC2154  # build is assigned by win-build-dir.sh
cmake --install "${build}"
${GITHUB_ACTIONS+echo "::endgroup::"}

# Always run: it keeps a cached file that matches the pin and replaces any other.
${GITHUB_ACTIONS+echo "::group::Fetching MSYS2 files"}
"${repo_root}/packaging/windows/fetch-msys2-installer.py" base /msys2-base.tar.zst
"${repo_root}/packaging/windows/fetch-msys2-installer.py" packages /msys2-packages
${GITHUB_ACTIONS+echo "::endgroup::"}

${GITHUB_ACTIONS+echo "::group::Licenses"}
if [ ! -f "/gpl-3.0.txt" ]; then
    cp "${repo_root}/LICENSE" /gpl-3.0.txt
fi

if [ ! -f "/cloud.txt" ]; then
    curl -o /cloud.txt "https://app.netdata.cloud/LICENSE.txt"
fi
${GITHUB_ACTIONS+echo "::endgroup::"}

# The installer base is a snapshot: upgrade it with the packages pinned in fetch-msys2-installer.py, so the MSI ships
# the fixes MSYS2 published after it.
install_msys2_packages() {
    local root=/opt/netdata/msys64 pkgdir=/msys2-packages pkg name version installed hook hookdir
    local -a pacman_root=(--root "${root}" --dbpath "${root}/var/lib/pacman")
    local -A pinned=()

    for pkg in "${pkgdir}"/*.pkg.tar.zst; do
        name="$(pacman -Qp "${pkg}")"
        version="${name#* }"
        name="${name% *}"
        if ! installed="$(pacman -Q "${pacman_root[@]}" "${name}")"; then
            echo "The MSYS2 base does not have ${name}; the pins only upgrade packages it bundles." >&2
            exit 1
        fi
        installed="${installed#* }"
        if [ "$(vercmp "${installed}" "${version}")" -ge 0 ]; then
            echo "The MSYS2 base has ${name} ${installed}, not older than the pin ${version}; drop the pin." >&2
            exit 1
        fi
        # There is no chroot on MSYS2, so pacman would run install scripts against the build host.
        if tar -tf "${pkg}" .INSTALL > /dev/null 2>&1; then
            echo "${name} ${version} has an install script, which pacman would run on the build host; review it." >&2
            exit 1
        fi
        pinned["${name}"]="${version}"
    done

    # For the same reason, override each of the tree's hooks with one that never triggers.
    hookdir="$(mktemp -d)"
    for hook in "${root}"/usr/share/libalpm/hooks/*.hook; do
        cat > "${hookdir}/${hook##*/}" << 'HOOK'
[Trigger]
Type = Path
Operation = Install
Target = netdata-disabled-hook

[Action]
When = PreTransaction
Exec = /usr/bin/true
HOOK
    done

    pacman -U "${pacman_root[@]}" --cachedir "${pkgdir}" --hookdir "${hookdir}" --logfile "${hookdir}/pacman.log" \
        --noconfirm "${pkgdir}"/*.pkg.tar.zst
    if grep -F "[ALPM] running '" "${hookdir}/pacman.log" >&2; then
        echo "pacman ran hooks against the build host." >&2
        exit 1
    fi
    rm -rf "${hookdir}"

    for name in "${!pinned[@]}"; do
        installed="$(pacman -Q "${pacman_root[@]}" "${name}")"
        if [ "${installed#* }" != "${pinned[${name}]}" ]; then
            echo "Bundled ${installed}, expected ${name} ${pinned[${name}]}." >&2
            exit 1
        fi
    done
    pacman -Qkk "${pacman_root[@]}" "${!pinned[@]}"
}

# What the Rust agent ships of MSYS2, as tools beside it: bash with what alarm-notify.sh, scripts of users, edit-config
# and update-ca-trust call, and msys2.exe, the window with a shell of the documentation. With all that these packages
# depend on, and without pacman, so nothing can be added to the installation.
msys2_tools=(bash ca-certificates coreutils curl filesystem findutils gawk grep gzip mintty msys2-launcher msys2-runtime
             nano sed util-linux which)

# Move those packages from the MSYS2 tree to the place of the agent.
move_msys2_tools() {
    local root=/opt/netdata/msys64 licenses=/opt/netdata/usr/share/licenses/msys2 name
    local -a pacman_root=(--root "${root}" --dbpath "${root}/var/lib/pacman") packages

    for name in "${msys2_tools[@]}"; do
        pactree --dbpath "${root}/var/lib/pacman" --linear --unique "${name}"
    done | sort -u > /tmp/netdata-msys2-packages
    mapfile -t packages < /tmp/netdata-msys2-packages

    # Their licences ask to name them and to say where the sources are. The packages themselves have no text of the GPL.
    mkdir -p "${licenses}"
    LC_ALL=C pacman -Qi "${pacman_root[@]}" "${packages[@]}" |
        grep -E '^(Name|Version|URL|Licenses) |^$' > "${licenses}/packages.txt"
    echo "Sources: https://repo.msys2.org/msys/sources/" >> "${licenses}/packages.txt"
    cp "${repo_root}/LICENSE" "${licenses}/GPL-3.0.txt"

    # Without documentation, translations, what starts the other environments of MSYS2, and all but a few terminals.
    # What the scripts of ca-certificates have made is in no package.
    {
        LC_ALL=C pacman -Qlq "${pacman_root[@]}" "${packages[@]}" | sed "s|^${root}/||" | grep -v '/$'
        (cd "${root}" && find etc/pki usr/ssl ! -type d)
    } | sort -u | grep -Ev \
        -e '^usr/share/(doc|info|locale|man)/' -e '^(clang|mingw|ucrt)[^/]*[.](exe|ico|ini)$' |
        awk '!/^usr\/(share|lib)\/terminfo\// || /\/(cygwin|dumb|ms-terminal|xterm|xterm-256color)$/' \
        > /tmp/netdata-msys2-files

    tar -C "${root}" -cf - -T /tmp/netdata-msys2-files | tar -C /opt/netdata -xf -
    rm /tmp/netdata-msys2-packages /tmp/netdata-msys2-files
}

# netdata is built against the newest MSYS2 packages while the base is a snapshot, so a library that changes its DLL
# name upstream (OpenSSL 3 -> 4) leaves the MSI without a DLL it needs, or strands base tools on the old name.
# Fail the build when an MSYS DLL that a shipped executable or DLL imports is not in the tree.
check_msys_dll_imports() {
    local root=/opt/netdata imports dll file missing=0

    command -v objdump > /dev/null || { echo "objdump is needed to check the MSYS DLL imports." >&2; exit 1; }

    # A file that cannot be read fails the check rather than going unchecked.
    imports="$(find "${root}" -type f \( -iname '*.exe' -o -iname '*.dll' \) -print0 |
               xargs -0 objdump -p |
               awk '/:[ \t]+file format / { file = $0; sub(/:[ \t]+file format .*/, "", file) }
                    /DLL Name: msys-/ { print $3 "\t" file }' | sort -u)" || {
        echo "Could not read the DLL imports of the files in ${root}." >&2
        exit 1
    }
    [ -n "${imports}" ] || { echo "Found no MSYS DLL imports in ${root}." >&2; exit 1; }

    while IFS=$'\t' read -r dll file; do
        if [ ! -e "${root}/usr/bin/${dll}" ]; then
            echo "${file} imports ${dll}, which is missing from the staged usr/bin." >&2
            missing=1
        fi
    done <<< "${imports}"

    [ "${missing}" -eq 0 ] || exit 1
}

${GITHUB_ACTIONS+echo "::group::Copy Files"}
# Upgrade the freshly unpacked base, and replace the package database a previous run left in /opt/netdata, so pacman
# never sees two versions of a package.
rm -rf /opt/netdata/msys64/
tar -xf /msys2-base.tar.zst -C /opt/netdata/ || exit 1
install_msys2_packages
if [ -n "${rust_agent}" ]; then
    move_msys2_tools
else
    rm -rf /opt/netdata/var/lib/pacman/local/
    cp -R /opt/netdata/msys64/* /opt/netdata/ || exit 1
fi
cp "${repo_root}/packaging/windows/copy_files.ps1" /opt/netdata/usr/libexec/netdata/ || exit 1
rm -rf /opt/netdata/msys64/
check_msys_dll_imports
${GITHUB_ACTIONS+echo "::endgroup::"}

${GITHUB_ACTIONS+echo "::group::Configure Editor"}
if [ -f "/opt/netdata/etc/profile" ]; then
    echo 'EDITOR="/usr/bin/nano.exe"' >> /opt/netdata/etc/profile
fi
${GITHUB_ACTIONS+echo "::endgroup::"}

# TODO: We will have a PR to adjust CAB file creation and sign. This is only adding necessary structure
#${GITHUB_ACTIONS+echo "::group::CAB file"}
#mkdir "${build}/driver"
#cp "${build}/usr/bin/netdata_driver.*" "${build}/driver"
#powershell.exe -ExecutionPolicy Bypass -File "${repo_root}/packaging/windows/generate-driver-catalog.ps1"
#${GITHUB_ACTIONS+echo "::endgroup::"}
