# SPDX-License-Identifier: GPL-3.0-or-later
#
# The package 'netdata' with nd-manager, which installs and runs the releases of the Agent, and the files of the archive for
# systems without packages: see README.md.

cmake_minimum_required(VERSION 3.16.0...3.30)

set(NETDATA_VERSION "" CACHE STRING "The version that nd-manager was built with: v3.0.0 or v3.0.0-12-nightly")
set(PROGRAMS "" CACHE PATH "The directory with the static nd-manager: see make-programs.sh")
set(FORMAT "" CACHE STRING "DEB, RPM or ARCHIVE")
set(ARCH "" CACHE STRING "The processor of the programs, as uname -m prints it")
# It stays when newer versions come out: those who changed have no need for further versions of the empty packages.
set(OLD_PACKAGES_BELOW "3.0.0~" CACHE STRING "The first version of this package. Those it replaces are older")

if(NOT NETDATA_VERSION MATCHES "^v([0-9]+)\\.([0-9]+)\\.([0-9]+)(-([0-9]+)-nightly)?$")
  message(FATAL_ERROR "NETDATA_VERSION '${NETDATA_VERSION}' is not a version like v3.0.0 or v3.0.0-12-nightly")
endif()
set(MAJOR_VERSION "${CMAKE_MATCH_1}")
# As in packaging/cmake/Modules/NetdataVersion.cmake.
set(PACKAGE_VERSION "${CMAKE_MATCH_1}.${CMAKE_MATCH_2}.${CMAKE_MATCH_3}")
if(CMAKE_MATCH_5)
  string(APPEND PACKAGE_VERSION ".${CMAKE_MATCH_5}.nightly")
endif()

project(netdata-manager-package VERSION "${CMAKE_MATCH_1}.${CMAKE_MATCH_2}.${CMAKE_MATCH_3}"
        HOMEPAGE_URL "https://www.netdata.cloud/" LANGUAGES NONE)

string(REPLACE "~" "" _first "${OLD_PACKAGES_BELOW}")
if(PACKAGE_VERSION VERSION_LESS _first)
  message(FATAL_ERROR "Version ${PACKAGE_VERSION} cannot replace packages below ${OLD_PACKAGES_BELOW}: set OLD_PACKAGES_BELOW")
endif()

if(NOT FORMAT MATCHES "^(DEB|RPM|ARCHIVE)$")
  message(FATAL_ERROR "FORMAT must be DEB, RPM or ARCHIVE, not '${FORMAT}'")
endif()
if(NOT ARCH)
  set(ARCH "${CMAKE_HOST_SYSTEM_PROCESSOR}")
endif()
set(DEB_ARCH_x86_64 amd64)
set(DEB_ARCH_aarch64 arm64)
set(DEB_ARCH_armv7l armhf)
set(DEB_ARCH_i686 i386)
if(NOT DEFINED DEB_ARCH_${ARCH})
  message(FATAL_ERROR "There is no name for packages of the processor '${ARCH}'")
endif()

if(NOT EXISTS "${PROGRAMS}/nd-manager")
  message(FATAL_ERROR "PROGRAMS has no nd-manager")
endif()
# What the package calls itself is what nd-manager compares releases with.
file(STRINGS "${PROGRAMS}/nd-manager" _versions REGEX "${NETDATA_VERSION}" LIMIT_COUNT 1)
if(NOT _versions)
  message(FATAL_ERROR "This nd-manager was not built as ${NETDATA_VERSION}")
endif()

# ----------------------------------------------------------------------------------------------------------------------
# The packages of earlier versions. What is new in packaging/cmake/Modules/Packaging.cmake has to be added here.

set(OLD_PACKAGES netdata-dashboard netdata-ip-intel-data)
foreach(plugin apps chartsd cups debugfs dem ebpf freeipmi go ha ibm ibm-libs ipmi journal-viewer netflow network-viewer
               nfacct otel otelcol perf pythond scripts slabinfo systemd-journal systemd-units wmi xenstat)
  list(APPEND OLD_PACKAGES netdata-plugin-${plugin})
endforeach()
if(FORMAT STREQUAL "DEB")
  list(APPEND OLD_PACKAGES netdata-ebpf-code-legacy)
else()
  list(APPEND OLD_PACKAGES netdata-ebpf-legacy-code netdata-user)
endif()
# The browser of DEM, which is for exactly one version of the Agent, and the only package with an epoch. nd-manager updates
# the Agent, so only the runtime that DEM downloads itself can have the same version. No package provides this name.
set(DEM_RUNTIME netdata-dem-runtime)
set(DEM_RUNTIME_BELOW "1:${OLD_PACKAGES_BELOW}")
set(DEM_RUNTIME_SUMMARY "Empty package for upgrades of Netdata")
set(DEM_RUNTIME_DESCRIPTION "DEM downloads its browser itself now. You can remove this package.")
set(DEM_RUNTIME_ADVICE "echo \"netdata-dem-runtime: this package has no browser any more. If you use browser tests of DEM, wait until\"
  echo \"'nd-manager status' shows that the Agent runs, and then run\"
  echo \"  /var/lib/netdata-manager/store/current/usr/libexec/netdata/netdata-dem-runtime.sh install --agent /usr/sbin/netdata --allow-download\"")

# ----------------------------------------------------------------------------------------------------------------------
# Files

set(REPO "${CMAKE_SOURCE_DIR}/../..")
set(sbindir_POST /usr/sbin)
set(nd_manager_POST /usr/sbin/nd-manager)
set(nd_manager_mode_POST run)
set(configdir_POST /etc/netdata)
set(cachedir_POST /var/cache/netdata)
set(varlibdir_POST /var/lib/netdata)
set(logdir_POST /var/log/netdata)
set(localstatedir_POST /var)
set(pkglibexecdir_POST /usr/libexec/netdata)
set(GENERATED "${CMAKE_BINARY_DIR}/files")

function(generate source name)
  file(READ "${source}" content)
  string(REGEX MATCHALL "@[A-Za-z_]+@" names "${content}")
  foreach(variable IN LISTS names)
    string(REPLACE "@" "" variable "${variable}")
    if(NOT DEFINED ${variable})
      message(FATAL_ERROR "${source}: ${variable} has no value")
    endif()
  endforeach()
  configure_file("${source}" "${GENERATED}/${name}" @ONLY)
endfunction()

if(FORMAT STREQUAL "DEB")
  set(UPDATER_TOOLS "apt-get")
  set(EXTRA_GROUPS "")
elseif(FORMAT STREQUAL "RPM")
  set(UPDATER_TOOLS "dnf yum zypper")
  set(EXTRA_GROUPS "video")
else()
  set(EXTRA_GROUPS "")
endif()

# A part of a script that others have in them.
macro(read_part variable source)
  file(READ "${source}" ${variable})
  string(CONFIGURE "${${variable}}" ${variable} @ONLY)
endmacro()
read_part(COMMON common.sh)
read_part(VERSIONS archive/versions.sh)
if(FORMAT STREQUAL "ARCHIVE")
  read_part(UPDATE archive/update.sh)
else()
  read_part(UPDATE update-packages.sh)
endif()

generate(${REPO}/system/systemd/netdata.service.nd-manager.in netdata.service)
generate(${REPO}/system/systemd/netdata-updater.service.in netdata-updater.service)
# Byte for byte that of earlier packages: dpkg asks about a configuration file that both the administrator and a new
# package have changed, and without a terminal it stops there.
generate(${REPO}/system/logrotate/netdata.in logrotate)
generate(netdata-updater.sh.in netdata-updater.sh)
string(TOLOWER "${FORMAT}" format)
if(FORMAT STREQUAL "ARCHIVE")
  # install.sh changes it if kickstart made the installation that this one replaces.
  file(WRITE "${GENERATED}/.install-type" "INSTALL_TYPE='manual-static'\nPREBUILT_ARCH='${ARCH}'\n")
else()
  file(WRITE "${GENERATED}/.install-type"
       "INSTALL_TYPE='binpkg-${format}'\nPREBUILT_ARCH='${ARCH}'\nPREBUILT_DISTRO='linux'\n")
endif()

# Every install() needs the component. One without it would silently not be in the package.
macro(add)
  install(${ARGN} COMPONENT netdata)
endmacro()

add(PROGRAMS ${PROGRAMS}/nd-manager DESTINATION usr/sbin)
add(PROGRAMS netdata.sh DESTINATION usr/sbin RENAME netdata)
add(PROGRAMS ${GENERATED}/netdata-updater.sh DESTINATION usr/libexec/netdata)
add(PROGRAMS ${REPO}/packaging/installer/netdata-uninstaller.sh DESTINATION usr/libexec/netdata)

# The other commands of earlier packages are those of the active release.
set(COMMANDS log2journal nd-run netdata-claim.sh netdata-support-bundle netdatacli systemd-cat-native)
if(NOT FORMAT STREQUAL "DEB")
  # In DEBs these were files of plugin packages, and dpkg could not go back to those if this package had them. postinst
  # makes them.
  list(APPEND COMMANDS nd-mcp topology-ip-intel-downloader)
endif()
foreach(command IN LISTS COMMANDS)
  file(CREATE_LINK /var/lib/netdata-manager/store/current/usr/sbin/${command} ${GENERATED}/${command} SYMBOLIC)
  add(FILES ${GENERATED}/${command} DESTINATION usr/sbin)
endforeach()

add(FILES ${GENERATED}/netdata.service netdata-migrate.service ${GENERATED}/netdata-updater.service
          ${REPO}/system/systemd/netdata-updater.timer DESTINATION usr/lib/systemd/system)
# Here and not in the unit, because administrators may have a unit of their own in /etc.
file(CREATE_LINK ../netdata-migrate.service ${GENERATED}/netdata-migrate.service SYMBOLIC)
add(FILES ${GENERATED}/netdata-migrate.service DESTINATION usr/lib/systemd/system/netdata.service.wants)
add(FILES ${REPO}/system/systemd/journald@netdata.conf DESTINATION usr/lib/systemd/journald@netdata.conf.d
    RENAME netdata.conf)
add(FILES tmpfiles.conf DESTINATION usr/lib/tmpfiles.d RENAME netdata.conf)
# Not the name that the old netdata-user has: dpkg could not go back to that.
add(FILES sysusers.conf DESTINATION usr/lib/sysusers.d RENAME netdata-manager.conf)

add(PROGRAMS ${REPO}/system/edit-config DESTINATION etc/netdata)
add(FILES ${GENERATED}/.install-type DESTINATION etc/netdata)
add(FILES ${GENERATED}/logrotate DESTINATION etc/logrotate.d RENAME netdata)
# Where users put files of their own.
foreach(directory custom-plugins.d health.d ssl statsd.d)
  file(MAKE_DIRECTORY "${GENERATED}/${directory}")
  add(DIRECTORY ${GENERATED}/${directory} DESTINATION etc/netdata)
endforeach()

file(GLOB scripts RELATIVE "${CMAKE_SOURCE_DIR}/${format}" "${CMAKE_SOURCE_DIR}/${format}/*.in")
foreach(script IN LISTS scripts)
  string(REPLACE ".in" "" name "${script}")
  generate(${format}/${script} scripts/${name})
endforeach()

# ----------------------------------------------------------------------------------------------------------------------
# The archive: make-packages.sh lists the installed files and packs them. CPack has nothing to do.

if(FORMAT STREQUAL "ARCHIVE")
  add(PROGRAMS ${GENERATED}/scripts/install.sh DESTINATION usr/share/netdata-manager)
  return()
endif()

# ----------------------------------------------------------------------------------------------------------------------
# Both kinds of packages

set(CPACK_GENERATOR ${FORMAT})
set(CPACK_THREADS 0)
set(CPACK_STRIP_FILES NO)
set(CPACK_PACKAGE_VENDOR "Netdata Inc.")
set(CPACK_PACKAGE_VERSION "${PACKAGE_VERSION}")
set(CPACK_PACKAGE_DIRECTORY "${CMAKE_BINARY_DIR}/packages")
set(CPACK_PACKAGING_INSTALL_PREFIX "/")
set(CPACK_INSTALL_DEFAULT_DIRECTORY_PERMISSIONS
    OWNER_READ OWNER_WRITE OWNER_EXECUTE GROUP_READ GROUP_EXECUTE WORLD_READ WORLD_EXECUTE)
set(CPACK_COMPONENTS_ALL netdata)
set(CPACK_COMPONENTS_GROUPING IGNORE)
set(SUMMARY "Real-time monitoring: runs and updates the Netdata Agent")
set(DESCRIPTION "This package has nd-manager, which gets signed releases of the Netdata Agent,
runs them, and keeps them up to date. The Agent collects metrics every second,
stores them, and has dashboards, machine learning and alerts.")

set(COPYRIGHT ${REPO}/packaging/cmake/pkg-files/copyright)
install(FILES ${COPYRIGHT} DESTINATION usr/share/doc/${DEM_RUNTIME} COMPONENT ${DEM_RUNTIME} EXCLUDE_FROM_ALL)

if(FORMAT STREQUAL "DEB")
  # --------------------------------------------------------------------------------------------------------------------
  set(CPACK_DEB_COMPONENT_INSTALL YES)
  set(CPACK_DEBIAN_ENABLE_COMPONENT_DEPENDS NO)
  set(CPACK_DEBIAN_FILE_NAME DEB-DEFAULT)
  set(CPACK_DEBIAN_PACKAGE_SHLIBDEPS NO)
  set(CPACK_DEBIAN_COMPRESSION_TYPE xz)
  set(CPACK_DEBIAN_PACKAGE_MAINTAINER "Netdata Builder <bot@netdata.cloud>")
  # CPACK_PACKAGE_DESCRIPTION_SUMMARY is not set, because every package would get it as its first line.

  # Also for the empty ones: see packaging/cmake/Modules/Packaging.cmake.
  set(CPACK_DEBIAN_PACKAGE_ARCHITECTURE "${DEB_ARCH_${ARCH}}")

  add(FILES ${COPYRIGHT} DESTINATION usr/share/doc/netdata)
  add(FILES archive/init.d DESTINATION usr/share/netdata-manager)

  set(breaks)
  set(provides)
  foreach(name IN LISTS OLD_PACKAGES)
    list(APPEND breaks "${name} (<< ${OLD_PACKAGES_BELOW})")
    list(APPEND provides "${name} (= ${PACKAGE_VERSION})")
  endforeach()
  list(APPEND breaks "${DEM_RUNTIME} (<< ${DEM_RUNTIME_BELOW})")
  # Those of Debian and Ubuntu.
  set(distribution netdata-apache2 netdata-core netdata-core-no-sse netdata-plugins-bash netdata-plugins-python netdata-web)
  list(JOIN breaks ", " CPACK_DEBIAN_NETDATA_PACKAGE_BREAKS)
  list(JOIN provides ", " CPACK_DEBIAN_NETDATA_PACKAGE_PROVIDES)
  list(JOIN distribution ", " CPACK_DEBIAN_NETDATA_PACKAGE_CONFLICTS)
  set(CPACK_DEBIAN_NETDATA_PACKAGE_REPLACES
      "${CPACK_DEBIAN_NETDATA_PACKAGE_BREAKS}, ${CPACK_DEBIAN_NETDATA_PACKAGE_CONFLICTS}")
  set(CPACK_DEBIAN_NETDATA_PACKAGE_NAME netdata)
  set(CPACK_DEBIAN_NETDATA_PACKAGE_SECTION net)
  # For useradd. Every system that had the earlier packages has it, so it holds back no upgrade.
  set(CPACK_DEBIAN_NETDATA_PACKAGE_DEPENDS "passwd")
  set(CPACK_DEBIAN_NETDATA_PACKAGE_RECOMMENDS "ca-certificates")
  # The component 'ibm' needs it. The earlier netdata-plugin-ibm brought it along, and without a package that names it, apt
  # and unattended-upgrades would remove it after the upgrade.
  set(CPACK_DEBIAN_NETDATA_PACKAGE_SUGGESTS "unixodbc")
  set(CPACK_COMPONENT_NETDATA_DESCRIPTION "${SUMMARY}\n${DESCRIPTION}")
  file(WRITE "${GENERATED}/conffiles" "/etc/logrotate.d/netdata\n")
  set(CPACK_DEBIAN_NETDATA_PACKAGE_CONTROL_EXTRA
      ${GENERATED}/conffiles ${GENERATED}/scripts/preinst ${GENERATED}/scripts/postinst ${GENERATED}/scripts/prerm
      ${GENERATED}/scripts/postrm)
  set(CPACK_DEBIAN_PACKAGE_CONTROL_STRICT_PERMISSION YES)

  # 'apt upgrade' removes no package, so without a new version of the old ones it would keep everything back. There is no
  # Breaks for netdata-user: the earlier netdata pre-depends on it, and dpkg could not go back.
  foreach(name IN LISTS OLD_PACKAGES ITEMS netdata-user)
    string(TOUPPER "${name}" key)
    list(APPEND CPACK_COMPONENTS_ALL ${name})
    install(FILES ${COPYRIGHT} DESTINATION usr/share/doc/${name} COMPONENT ${name})
    set(CPACK_DEBIAN_${key}_PACKAGE_NAME ${name})
    set(CPACK_DEBIAN_${key}_PACKAGE_SECTION oldlibs)
    set(CPACK_DEBIAN_${key}_PACKAGE_DEPENDS "netdata (>= ${OLD_PACKAGES_BELOW})")
    set(CPACK_COMPONENT_${key}_DESCRIPTION
        "Empty package for upgrades of Netdata\nThe package 'netdata' has taken its place. You can remove this one.")
  endforeach()

  # An epoch is for all packages of a run of cpack, so make-packages.sh makes this one in a second run.
  foreach(script preinst postinst prerm postrm)
    generate(deb/dem-runtime-${script}.in dem-runtime/${script})
  endforeach()
  set(CPACK_DEBIAN_NETDATA-DEM-RUNTIME_PACKAGE_NAME ${DEM_RUNTIME})
  set(CPACK_DEBIAN_NETDATA-DEM-RUNTIME_PACKAGE_SECTION oldlibs)
  set(CPACK_DEBIAN_NETDATA-DEM-RUNTIME_PACKAGE_DEPENDS "netdata (>= ${OLD_PACKAGES_BELOW})")
  # apt ignores files that have the colon of an epoch in their name.
  set(CPACK_DEBIAN_NETDATA-DEM-RUNTIME_FILE_NAME "${DEM_RUNTIME}_${PACKAGE_VERSION}_${DEB_ARCH_${ARCH}}.deb")
  set(CPACK_DEBIAN_NETDATA-DEM-RUNTIME_PACKAGE_CONTROL_EXTRA ${GENERATED}/dem-runtime/preinst
      ${GENERATED}/dem-runtime/postinst ${GENERATED}/dem-runtime/prerm ${GENERATED}/dem-runtime/postrm)
  set(CPACK_COMPONENT_NETDATA-DEM-RUNTIME_DESCRIPTION "${DEM_RUNTIME_SUMMARY}\n${DEM_RUNTIME_DESCRIPTION}")
  file(WRITE "${CMAKE_BINARY_DIR}/CPackDemRuntime.cmake" "include(\"${CMAKE_BINARY_DIR}/CPackConfig.cmake\")
set(CPACK_COMPONENTS_ALL ${DEM_RUNTIME})
set(CPACK_DEBIAN_PACKAGE_EPOCH 1)
")
else()
  # --------------------------------------------------------------------------------------------------------------------
  # One package only, so CPack uses the variables without a component.
  set(CPACK_RPM_COMPONENT_INSTALL NO)
  set(CPACK_MONOLITHIC_INSTALL NO)
  set(CPACK_RPM_FILE_NAME RPM-DEFAULT)
  set(CPACK_RPM_PACKAGE_NAME netdata)
  set(CPACK_RPM_PACKAGE_VERSION "${PACKAGE_VERSION}")
  set(CPACK_RPM_PACKAGE_RELEASE 1)
  set(CPACK_RPM_PACKAGE_ARCHITECTURE "${ARCH}")
  set(CPACK_RPM_PACKAGE_LICENSE "GPL-3.0-or-later")
  set(CPACK_RPM_PACKAGE_GROUP "Applications/System")
  set(CPACK_RPM_PACKAGE_URL "https://www.netdata.cloud/")
  set(CPACK_RPM_PACKAGE_SUMMARY "${SUMMARY}")
  set(CPACK_RPM_PACKAGE_DESCRIPTION "${DESCRIPTION}")
  set(CPACK_RPM_PACKAGE_AUTOREQPROV no)
  set(CPACK_RPM_PACKAGE_RECOMMENDS "ca-certificates")
  # Every rpm that is supported can read it.
  set(CPACK_RPM_COMPRESSION_TYPE xz)

  set(obsoletes)
  set(provides)
  foreach(name IN LISTS OLD_PACKAGES)
    list(APPEND obsoletes "${name} < ${OLD_PACKAGES_BELOW}")
    list(APPEND provides "${name} = ${PACKAGE_VERSION}")
  endforeach()
  # Those of EPEL, and one that ended.
  list(APPEND obsoletes netdata-conf netdata-data netdata-freeipmi netdata-plugin-logs-management)
  list(JOIN obsoletes ", " CPACK_RPM_PACKAGE_OBSOLETES)
  list(JOIN provides ", " CPACK_RPM_PACKAGE_PROVIDES)

  add(FILES ${REPO}/system/systemd/50-netdata.preset DESTINATION usr/lib/systemd/system-preset)
  # They belong to the administrator. Because the earlier package had them, rpm would take them away if this one did not
  # name them. As ghosts they are never installed or changed.
  file(WRITE "${GENERATED}/ghost" "")
  foreach(name netdata.conf netdata-updater.conf)
    add(FILES ${GENERATED}/ghost DESTINATION etc/netdata RENAME ${name})
    list(APPEND CPACK_RPM_USER_FILELIST "%ghost %config(noreplace) /etc/netdata/${name}")
  endforeach()
  list(APPEND CPACK_RPM_USER_FILELIST "%config(noreplace) /etc/logrotate.d/netdata")
  set(CPACK_RPM_EXCLUDE_FROM_AUTO_FILELIST_ADDITION /etc/logrotate.d /usr/lib/systemd /usr/lib/systemd/system
      /usr/lib/systemd/system-preset /usr/lib/sysusers.d /usr/lib/tmpfiles.d /usr/libexec /usr/sbin)

  set(CPACK_RPM_PRE_INSTALL_SCRIPT_FILE ${GENERATED}/scripts/pre)
  set(CPACK_RPM_POST_INSTALL_SCRIPT_FILE ${GENERATED}/scripts/post)
  set(CPACK_RPM_PRE_UNINSTALL_SCRIPT_FILE ${GENERATED}/scripts/preun)
  set(CPACK_RPM_POST_UNINSTALL_SCRIPT_FILE ${GENERATED}/scripts/postun)
  set(CPACK_RPM_POST_TRANS_SCRIPT_FILE ${GENERATED}/scripts/posttrans)

  # If 'netdata' obsoleted it, the script for the removal of the earlier package would run. That one stops the Agent, and
  # where it fails, rpm could never remove the package. For an upgrade it does nothing. Made in a second run, as for DEB.
  file(WRITE "${CMAKE_BINARY_DIR}/CPackDemRuntime.cmake" "include(\"${CMAKE_BINARY_DIR}/CPackConfig.cmake\")
set(CPACK_INSTALL_CMAKE_PROJECTS \"${CMAKE_BINARY_DIR};${PROJECT_NAME};${DEM_RUNTIME};/\")
set(CPACK_RPM_PACKAGE_NAME ${DEM_RUNTIME})
set(CPACK_RPM_PACKAGE_EPOCH 1)
set(CPACK_RPM_PACKAGE_REQUIRES \"netdata >= ${OLD_PACKAGES_BELOW}\")
set(CPACK_RPM_PACKAGE_SUMMARY \"${DEM_RUNTIME_SUMMARY}\")
set(CPACK_RPM_PACKAGE_DESCRIPTION \"${DEM_RUNTIME_DESCRIPTION}\")
set(CPACK_RPM_POST_INSTALL_SCRIPT_FILE ${GENERATED}/scripts/dem-runtime-post)
foreach(variable PACKAGE_OBSOLETES PACKAGE_PROVIDES PACKAGE_RECOMMENDS USER_FILELIST PRE_INSTALL_SCRIPT_FILE
                 PRE_UNINSTALL_SCRIPT_FILE POST_UNINSTALL_SCRIPT_FILE POST_TRANS_SCRIPT_FILE)
  unset(CPACK_RPM_\${variable})
endforeach()
")
  # The programs are finished. The rest is for builds that can be repeated.
  set(CPACK_RPM_SPEC_MORE_DEFINE "%global __os_install_post %{nil}
%global _build_id_links none
%global use_source_date_epoch_as_buildtime 1
%global clamp_mtime_to_source_date_epoch 1
%global _buildhost netdata")
endif()

include(CPack)
