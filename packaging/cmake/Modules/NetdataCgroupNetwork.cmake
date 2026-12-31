# SPDX-License-Identifier: GPL-3.0-or-later
# cgroup-network: the cgroup network-namespace resolver.
#
# include()d from the root file, so paths resolve against the repository and
# build roots; nothing here may use CMAKE_CURRENT_LIST_DIR.
#
# Its source list, executable and install rule move together, so nothing here
# takes part in the NETDATA_FILES/LIBNETDATA_FILES composition.

include_guard()

if(ENABLE_PLUGIN_CGROUP_NETWORK)
    if(cgroup-network IN_LIST NETDATA_RUST_PROGRAMS)
        netdata_install_rust_program(cgroup-network COMPONENT netdata DESTINATION ${PLUGINS_DEST})
    else()
        set(CGROUP_NETWORK_FILES src/collectors/cgroups.plugin/cgroup-network.c)

        add_executable(cgroup-network ${CGROUP_NETWORK_FILES})
        target_link_libraries(cgroup-network libnetdata)

        install(TARGETS cgroup-network
                COMPONENT netdata
                DESTINATION ${PLUGINS_DEST})
    endif()
endif()
