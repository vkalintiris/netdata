# SPDX-License-Identifier: GPL-3.0-or-later
# systemd-journal.plugin: the Rust plugin that serves the logs of the systemd journals of a host.
#
# include()d from the root file, so paths resolve against the repository and
# build roots; nothing here may use CMAKE_CURRENT_LIST_DIR.

include_guard()

if(ENABLE_PLUGIN_SYSTEMD_JOURNAL)
    # Not corrosion_install(): Cargo does not accept the dot of the installed name in the name of a binary.
    install(PROGRAMS $<TARGET_FILE:systemd-journal-plugin>
            RENAME systemd-journal.plugin
            COMPONENT plugin-systemd-journal
            DESTINATION ${PLUGINS_DEST})

    netdata_add_deb_copyright(plugin-systemd-journal netdata-plugin-systemd-journal)
endif()
