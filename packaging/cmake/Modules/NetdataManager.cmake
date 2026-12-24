# SPDX-License-Identifier: GPL-3.0-or-later
# nd-manager for an installation from source: the program, its policy, and the service files that start it.
#
# Packages, static releases and container images get nd-manager in other ways: see packaging/manager and packaging/oci.
#
# include()d from the root file, so paths resolve against the repository and
# build roots; nothing here may use CMAKE_CURRENT_LIST_DIR.

include_guard()

if(ENABLE_ND_MANAGER)
    # Not in usr/sbin: there it means that a package or an archive installed it, with a store and updates.
    corrosion_install(TARGETS nd-manager
                      PERMISSIONS OWNER_READ OWNER_WRITE OWNER_EXECUTE GROUP_READ GROUP_EXECUTE WORLD_READ WORLD_EXECUTE
                      RUNTIME DESTINATION ${LIBEXEC_DEST}
                      COMPONENT netdata)
    install(FILES src/crates/nd-manager/policy.json
            COMPONENT netdata
            DESTINATION ${LIBDIR_DEST}/nd-manager)
endif()

# Copies a service file of the archive to TARGET, and replaces texts in it: pairs of the old and the new one follow. A text
# that is not there is an error, because the service would start something else.
function(netdata_manager_service_file SOURCE TARGET)
    file(READ "packaging/manager/archive/${SOURCE}" _content)
    set(_pairs ${ARGN})
    while(_pairs)
        list(GET _pairs 0 _from)
        list(GET _pairs 1 _to)
        list(REMOVE_AT _pairs 0 1)
        string(FIND "${_content}" "${_from}" _at)
        if(_at EQUAL -1)
            message(FATAL_ERROR "packaging/manager/archive/${SOURCE} has no '${_from}' any more: change NetdataManager.cmake too")
        endif()
        string(REPLACE "${_from}" "${_to}" _content "${_content}")
    endwhile()
    # Here it does not.
    string(REPLACE "runs and updates the" "runs the" _content "${_content}")
    file(WRITE "${CMAKE_BINARY_DIR}/${TARGET}" "${_content}")
endfunction()

# The files that system/install-service.sh takes, under the names that it knows.
function(netdata_install_manager_services)
    set(nd_manager_POST "${NETDATA_RUNTIME_PREFIX}/${LIBEXEC_DEST}/nd-manager")
    set(_release "${NETDATA_RUNTIME_PREFIX}")
    if(_release STREQUAL "")
        set(_release "/")
    endif()
    set(nd_manager_mode_POST "--release ${_release} --user ${NETDATA_USER}")

    set(_unit ${CMAKE_BINARY_DIR}/system/nd-manager/systemd/netdata.service)
    configure_file(system/systemd/netdata.service.nd-manager.in ${_unit} @ONLY)
    if(ENABLE_PLUGIN_XENSTAT)
        # Packages do not have this plugin, so their unit does not allow this.
        file(READ ${_unit} _content)
        string(REPLACE "\n# Sandboxing\n"
                       "# is required for xenstat.plugin\nCapabilityBoundingSet=CAP_IPC_LOCK\n\n# Sandboxing\n"
                       _changed "${_content}")
        if(_changed STREQUAL _content)
            message(FATAL_ERROR "system/systemd/netdata.service.nd-manager.in has changed: change NetdataManager.cmake too")
        endif()
        file(WRITE ${_unit} "${_changed}")
    endif()
    # Earlier versions of systemd ignore what they do not know.
    foreach(_name netdata.service netdata.service.v235)
        install(FILES ${_unit}
                COMPONENT netdata
                DESTINATION ${SYSTEM_DEST}/systemd
                RENAME ${_name})
    endforeach()

    set(_command "/usr/sbin/nd-manager run" "${nd_manager_POST} ${nd_manager_mode_POST}")
    # A static installation is another one here, and its Agent is none of the business of this service.
    set(_no_static "static_pidfile=/opt/netdata/var/run/netdata/netdata.pid" "static_pidfile=/dev/null")
    netdata_manager_service_file(runit system/nd-manager/runit/run ${_command})
    netdata_manager_service_file(dinit system/nd-manager/dinit/netdata ${_command})
    netdata_manager_service_file(openrc system/nd-manager/openrc/init.d/netdata
            "command=/usr/sbin/nd-manager" "command=${nd_manager_POST}"
            "command_args=\"run " "command_args=\"${nd_manager_mode_POST} "
            ${_no_static})
    netdata_manager_service_file(init.d system/nd-manager/init.d/netdata
            "program=/usr/sbin/nd-manager" "program=${nd_manager_POST}"
            "\"\${program}\" run " "\"\${program}\" ${nd_manager_mode_POST} "
            ${_no_static})

    install(FILES ${CMAKE_BINARY_DIR}/system/nd-manager/runit/run
            COMPONENT netdata DESTINATION ${SYSTEM_DEST}/runit)
    install(FILES ${CMAKE_BINARY_DIR}/system/nd-manager/dinit/netdata
            COMPONENT netdata DESTINATION ${SYSTEM_DEST}/dinit)
    install(FILES ${CMAKE_BINARY_DIR}/system/nd-manager/openrc/init.d/netdata
            COMPONENT netdata DESTINATION ${SYSTEM_DEST}/openrc/init.d)
    install(FILES system/openrc/conf.d/netdata.nd-manager
            COMPONENT netdata DESTINATION ${SYSTEM_DEST}/openrc/conf.d
            RENAME netdata)
    # It needs no tool of a distribution, so one file is enough for both. The installer also uses it where nothing manages
    # services, and executes it there.
    foreach(_kind initd lsb)
        install(PROGRAMS ${CMAKE_BINARY_DIR}/system/nd-manager/init.d/netdata
                COMPONENT netdata DESTINATION ${SYSTEM_DEST}/${_kind}/init.d)
    endforeach()
endfunction()
