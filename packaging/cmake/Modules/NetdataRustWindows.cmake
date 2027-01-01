# SPDX-License-Identifier: GPL-3.0-or-later
# The Rust programs of the agent on Windows, where NetdataRust.cmake includes this in place of its own contents.
#
# The same functions as there, without Corrosion: one cargo command builds all programs with Microsoft's linker, then
# they are copied into the build directory under the names of those in C, where CI signs them. packaging/windows/build-rust.ps1
# gives CMake the environment in which mc, rc and link are found.

include_guard()

# As in NetdataRust.cmake.
function(netdata_install_rust_program binary)
  cmake_parse_arguments(PARSE_ARGV 1 arg "" "COMPONENT;DESTINATION;PACKAGE" "PERMISSIONS")
  if(NOT arg_PACKAGE)
    set(arg_PACKAGE "${binary}")
  endif()
  string(REGEX REPLACE "-plugin$" ".plugin" installed "${binary}")
  string(REPLACE "-" "_" pdb "${binary}")
  set_property(GLOBAL APPEND PROPERTY NETDATA_RUST_PROGRAMS_CARGO_ARGS --package "${arg_PACKAGE}" --bin "${binary}")
  set_property(GLOBAL APPEND PROPERTY NETDATA_RUST_PROGRAMS_COPY
          COMMAND "${CMAKE_COMMAND}" -E copy "${NETDATA_RUST_OUT}/${binary}.exe" "${CMAKE_BINARY_DIR}/${installed}.exe"
          COMMAND "${CMAKE_COMMAND}" -E copy "${NETDATA_RUST_OUT}/${pdb}.pdb" "${CMAKE_BINARY_DIR}/pdb")
  install(PROGRAMS "${CMAKE_BINARY_DIR}/${installed}.exe"
          COMPONENT "${arg_COMPONENT}"
          DESTINATION "${arg_DESTINATION}")
endfunction()

function(netdata_add_rust_target)
  get_property(cargo_args GLOBAL PROPERTY NETDATA_RUST_PROGRAMS_CARGO_ARGS)
  get_property(copy GLOBAL PROPERTY NETDATA_RUST_PROGRAMS_COPY)
  get_property(environment GLOBAL PROPERTY NETDATA_RUST_PROGRAMS_ENV)
  file(MAKE_DIRECTORY "${CMAKE_BINARY_DIR}/pdb")
  # Cargo knows what is out of date, so it is asked in every build.
  add_custom_target(rust-programs ALL
          COMMAND "${CMAKE_COMMAND}" -E env ${environment}
                  "${CARGO_EXECUTABLE}" build --locked --profile "${NETDATA_RUST_PROFILE}"
                  --target x86_64-pc-windows-msvc --target-dir "${NETDATA_RUST_TARGET_DIR}" ${cargo_args}
          ${copy}
          WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}/src/crates"
          DEPENDS ${NETDATA_RUST_RESOURCES}
          COMMENT "Building the Rust programs"
          USES_TERMINAL
          VERBATIM)
endfunction()

# The call in the root file comes before the daemon is added.
function(netdata_build_rust_programs)
  cmake_language(DEFER CALL netdata_add_rust_target)
endfunction()

if(NOT NETDATA_WINDOWS_NATIVE)
  return()
endif()

find_program(CARGO_EXECUTABLE cargo HINTS "$ENV{CARGO_HOME}/bin" "$ENV{USERPROFILE}/.cargo/bin" REQUIRED)

# Not below the build directory: CI signs every program there, and cargo leaves many behind.
set(NETDATA_RUST_TARGET_DIR "${CMAKE_SOURCE_DIR}/src/crates/target")
if(CMAKE_BUILD_TYPE STREQUAL "Debug")
  set(NETDATA_RUST_PROFILE dev)
  set(NETDATA_RUST_OUT "${NETDATA_RUST_TARGET_DIR}/x86_64-pc-windows-msvc/debug")
else()
  set(NETDATA_RUST_PROFILE release)
  set(NETDATA_RUST_OUT "${NETDATA_RUST_TARGET_DIR}/x86_64-pc-windows-msvc/release")
endif()

# The paths are those of Unix: the programs turn them into paths below the directory of the installation.
set_property(GLOBAL APPEND PROPERTY NETDATA_RUST_PROGRAMS_ENV
        "NETDATA_BUILD_VERSION=${NETDATA_VERSION_STRING}"
        "NETDATA_BUILD_CONFIG_DIR=${CONFIG_DIR}"
        "NETDATA_BUILD_STOCK_CONFIG_DIR=${LIBCONFIG_DIR}"
        "NETDATA_BUILD_STOCK_DATA_DIR=${STOCK_DATA_DIR}"
        "NETDATA_BUILD_LOG_DIR=${LOG_DIR}"
        "NETDATA_BUILD_WEB_DIR=${WEB_DIR}"
        "NETDATA_BUILD_CACHE_DIR=${CACHE_DIR}"
        "NETDATA_BUILD_LIB_DIR=${VARLIB_DIR}"
        "NETDATA_BUILD_PLUGINS_DIR=${PLUGINS_DIR}"
        "NETDATA_BUILD_RESOURCES=${CMAKE_BINARY_DIR}"
        "PCRE2_SYS_STATIC=1"
        # A bare Windows has no DLL of the C runtime.
        "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS=-Ctarget-feature=+crt-static"
        # The assembler parts come finished, without NASM.
        "AWS_LC_SYS_PREBUILT_NASM=1")

# See NetdataRust.cmake.
string(TOUPPER "$ENV{NETDATA_RUST_LTO}" _nd_rust_lto_env)
if(_nd_rust_lto_env MATCHES "^(OFF|0|NO|FALSE)$")
  set_property(GLOBAL APPEND PROPERTY NETDATA_RUST_PROGRAMS_ENV
          "CARGO_PROFILE_RELEASE_LTO=off"
          "CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16")
endif()
unset(_nd_rust_lto_env)

# Icon, manifest and version of the programs that a user starts. Their build.rs links these.
set(NETDATA_RUST_RESOURCES "")
foreach(_nd_name netdata netdatacli netdata_claim)
  configure_file(packaging/windows/resources/${_nd_name}.manifest.in
          ${CMAKE_SOURCE_DIR}/packaging/windows/resources/${_nd_name}.manifest @ONLY)
  configure_file(packaging/windows/resources/rust.rc.in ${_nd_name}-rust.rc @ONLY)
  add_custom_command(OUTPUT ${_nd_name}.res
          COMMAND rc /nologo /i . /fo "${CMAKE_BINARY_DIR}/${_nd_name}.res" "${CMAKE_BINARY_DIR}/${_nd_name}-rust.rc"
          DEPENDS "${CMAKE_BINARY_DIR}/${_nd_name}-rust.rc"
          WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}/packaging/windows/resources"
          VERBATIM)
  list(APPEND NETDATA_RUST_RESOURCES "${CMAKE_BINARY_DIR}/${_nd_name}.res")
endforeach()
unset(_nd_name)

# The messages and the channels of the event log, as a DLL without code.
foreach(_nd_name wevt_netdata.mc wevt_netdata_manifest.xml)
  configure_file(src/crates/agent/log/event-log/${_nd_name} ${_nd_name} COPYONLY)
endforeach()
unset(_nd_name)
file(TO_NATIVE_PATH "${CMAKE_BINARY_DIR}" _nd_build)
file(TO_NATIVE_PATH "${CMAKE_SOURCE_DIR}/src/libnetdata/log/wevt_netdata_compile.bat" _nd_compile)
add_custom_command(OUTPUT wevt_netdata.dll
        COMMAND "${_nd_compile}" "${_nd_build}" "${_nd_build}"
        DEPENDS "${CMAKE_BINARY_DIR}/wevt_netdata.mc" "${CMAKE_BINARY_DIR}/wevt_netdata_manifest.xml"
        VERBATIM)
add_custom_target(wevt_netdata ALL DEPENDS wevt_netdata.dll)
unset(_nd_build)
unset(_nd_compile)
install(FILES "${CMAKE_BINARY_DIR}/wevt_netdata.dll"
              "${CMAKE_BINARY_DIR}/wevt_netdata_manifest.xml"
              src/libnetdata/log/wevt_netdata_install.bat
        COMPONENT wevt_netdata_dll
        DESTINATION "${BINDIR}")
