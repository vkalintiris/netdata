# SPDX-License-Identifier: GPL-3.0-or-later
# The Rust programs of the agent on Windows, where NetdataRust.cmake includes this in place of its own contents.
#
# They are built by Microsoft's compiler, and CMake runs inside of MSYS2, whose own link.exe and gcc would get in the
# way. So nothing is built here: CMake writes rust-programs.ps1 into the build directory, which says what to build,
# packaging/windows/build-rust.ps1 builds it after CMake is done, and puts the programs where those in C would be.
# Without ENABLE_RUST_DAEMON and ENABLE_RUST_PLUGINS the file is not written.

include_guard()

# A variable for cargo. Rust programs turn paths like /etc/netdata into those below the directory of the installation.
function(netdata_set_rust_env name value)
  string(REPLACE "'" "''" value "${value}")
  set_property(GLOBAL APPEND_STRING PROPERTY NETDATA_RUST_BUILD "$env:${name} = '${value}'\n")
endfunction()

# Has a program built, as <name>.exe in the build directory.
#
#   netdata_add_rust_program(<binary> PACKAGE <package> [NAME <name>])
function(netdata_add_rust_program binary)
  cmake_parse_arguments(PARSE_ARGV 1 arg "" "PACKAGE;NAME" "")
  if(NOT arg_NAME)
    set(arg_NAME "${binary}")
  endif()
  set_property(GLOBAL APPEND_STRING PROPERTY NETDATA_RUST_BUILD
          "$programs += @{ Package = '${arg_PACKAGE}'; Binary = '${binary}'; Name = '${arg_NAME}' }\n")
endfunction()

# As in NetdataRust.cmake.
function(netdata_install_rust_program binary)
  cmake_parse_arguments(PARSE_ARGV 1 arg "" "COMPONENT;DESTINATION;PACKAGE" "PERMISSIONS")
  if(NOT arg_PACKAGE)
    set(arg_PACKAGE "${binary}")
  endif()
  string(REGEX REPLACE "-plugin$" ".plugin" installed "${binary}")
  netdata_add_rust_program("${binary}" PACKAGE "${arg_PACKAGE}" NAME "${installed}")
  install(PROGRAMS "${CMAKE_BINARY_DIR}/${installed}.exe"
          COMPONENT "${arg_COMPONENT}"
          DESTINATION "${arg_DESTINATION}")
endfunction()

function(netdata_write_rust_build)
  get_property(build GLOBAL PROPERTY NETDATA_RUST_BUILD)
  if(CMAKE_BUILD_TYPE STREQUAL "Debug")
    set(profile dev)
  else()
    set(profile release)
  endif()
  file(WRITE "${CMAKE_BINARY_DIR}/rust-programs.ps1"
          "# Written by CMake for packaging/windows/build-rust.ps1\n$cargoProfile = '${profile}'\n$programs = @()\n${build}")
endfunction()

# The call in the root file comes before the daemon is added, so the file is written when all is known.
function(netdata_build_rust_programs)
  cmake_language(DEFER CALL netdata_write_rust_build)
endfunction()

if(ENABLE_RUST_PLUGINS)
  netdata_set_rust_env(NETDATA_BUILD_VERSION "${NETDATA_VERSION_STRING}")
  netdata_set_rust_env(NETDATA_BUILD_CONFIG_DIR "${CONFIG_DIR}")
  netdata_set_rust_env(NETDATA_BUILD_STOCK_CONFIG_DIR "${LIBCONFIG_DIR}")
  netdata_set_rust_env(NETDATA_BUILD_STOCK_DATA_DIR "${STOCK_DATA_DIR}")
  netdata_set_rust_env(NETDATA_BUILD_LOG_DIR "${LOG_DIR}")
  netdata_set_rust_env(NETDATA_BUILD_WEB_DIR "${WEB_DIR}")
  netdata_set_rust_env(NETDATA_BUILD_CACHE_DIR "${CACHE_DIR}")
  netdata_set_rust_env(NETDATA_BUILD_LIB_DIR "${VARLIB_DIR}")
  netdata_set_rust_env(NETDATA_BUILD_PLUGINS_DIR "${PLUGINS_DIR}")

  # The icon and the manifest, those of the programs in C. build-rust.ps1 compiles the .rc beside each.
  foreach(_nd_name netdata netdatacli netdata_claim)
    configure_file(packaging/windows/resources/${_nd_name}.manifest.in
            ${CMAKE_SOURCE_DIR}/packaging/windows/resources/${_nd_name}.manifest @ONLY)
  endforeach()
  unset(_nd_name)

  # What the C agent installs beside its programs for the event log: the messages and the manifest of its channels.
  install(FILES "${CMAKE_BINARY_DIR}/wevt_netdata.dll"
                src/crates/agent/log/event-log/wevt_netdata_manifest.xml
                src/libnetdata/log/wevt_netdata_install.bat
          COMPONENT wevt_netdata_dll
          DESTINATION "${BINDIR}")
endif()
