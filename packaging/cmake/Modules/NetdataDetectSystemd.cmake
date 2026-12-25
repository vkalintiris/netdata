# SPDX-License-Identifier: GPL-3.0-or-later
# systemd API probes, not systemd discovery: SYSTEMD_FOUND comes from the
# pkg-config lookup in NetdataDependencies.cmake, and detect_systemd() runs only
# when it is set, probing the sd-bus surface (ENABLE_SYSTEMD_DBUS) that config.h turns into
# a compile-time fact.

include_guard()

include(CheckSymbolExists)
include(CMakePushCheckState)

macro(detect_systemd)
  if(SYSTEMD_FOUND)
    # The probes must link against SYSTEMD_LIBRARIES; push/pop keeps that
    # requirement from leaking into later check_* calls.
    cmake_push_check_state()
    set(CMAKE_REQUIRED_LIBRARIES "${CMAKE_REQUIRED_LIBRARIES};${SYSTEMD_LIBRARIES}")

    check_symbol_exists(sd_bus_default_system "systemd/sd-bus.h" HAVE_SD_BUS_DEFAULT_SYSTEM)
    check_symbol_exists(sd_bus_call_method "systemd/sd-bus.h" HAVE_SD_BUS_CALL_METHOD)
    check_symbol_exists(sd_bus_message_enter_container "systemd/sd-bus.h" HAVE_SD_BUS_MESSAGE_ENTER_CONTAINER)
    check_symbol_exists(sd_bus_message_read "systemd/sd-bus.h" HAVE_SD_BUS_MESSAGE_READ)
    check_symbol_exists(sd_bus_message_exit_container "systemd/sd-bus.h" HAVE_SD_BUS_MESSAGE_EXIT_CONTAINER)

    cmake_pop_check_state()
    set(HAVE_SYSTEMD True)
    if(HAVE_SD_BUS_DEFAULT_SYSTEM AND HAVE_SD_BUS_CALL_METHOD AND HAVE_SD_BUS_MESSAGE_ENTER_CONTAINER AND HAVE_SD_BUS_MESSAGE_READ AND HAVE_SD_BUS_MESSAGE_EXIT_CONTAINER)
      set(ENABLE_SYSTEMD_DBUS YES)
    endif()
  endif()
endmacro()
