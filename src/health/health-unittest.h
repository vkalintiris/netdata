// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_UNITTEST_H
#define NETDATA_HEALTH_UNITTEST_H

// netdata -W healthconfigtest, and a part of -W unittest: health beside other threads.
int health_unittest(void);

// netdata -W alertqueuetest: what is saved of the alerts, and what Netdata Cloud is told. The tests are in Rust.
int health_cloud_unittest(void);

#endif // NETDATA_HEALTH_UNITTEST_H
