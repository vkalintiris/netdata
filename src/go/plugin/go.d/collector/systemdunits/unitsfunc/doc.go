// SPDX-License-Identifier: GPL-3.0-or-later

// Package unitsfunc serves the Function systemd-list-units: one row for each unit that systemd has loaded. It asks
// systemd only while it answers a request, and it does not need a job of the systemdunits collector.
package unitsfunc
