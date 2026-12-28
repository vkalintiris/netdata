// SPDX-License-Identifier: GPL-3.0-or-later

// The hosts, for the crate `netdata-agent`. The contract of each function is in src/crates/netdata-agent/src/sys/hosts.rs.

#include "rrd.h"
#include "daemon/rust-bytes.h"

RRDHOST_ACQUIRED *nd_agent_host_entry_next(RRDHOST_ACQUIRED *after) {
    return (RRDHOST_ACQUIRED *)dictionary_acquired_item_next(rrdhost_root_index, (const DICTIONARY_ITEM *)after);
}

const char *nd_agent_host_entry_guid(const RRDHOST_ACQUIRED *entry) {
    return dictionary_acquired_item_name((const DICTIONARY_ITEM *)entry);
}

// call with rrd_rdlock() held
static nd_agent_host_pin_t rrdhost_pin_unsafe(RRDHOST *host, RRDHOST **pinned) {
    if(!rrdhost_pin_try(host))
        return ND_AGENT_HOST_PIN_BUSY;

    *pinned = host;
    return ND_AGENT_HOST_PIN_PINNED;
}

// The host of an entry, NULL if it is removed. Call with rrd_rdlock() held: the result is valid until rrd_rdunlock().
//
// A removal takes the host out of the index under the write lock before it frees it. So while the lock is held, the host of an
// entry that is still in the index is valid. The address of the host says nothing: it can be used again.
static RRDHOST *rrdhost_of_entry_unsafe(RRDHOST_ACQUIRED *entry) {
    RRDHOST_ACQUIRED *current = rrdhost_find_and_acquire(nd_agent_host_entry_guid(entry));
    RRDHOST *host = current == entry ? rrdhost_acquired_to_rrdhost(entry) : NULL;
    rrdhost_acquired_release(current);
    return host;
}

bool nd_agent_host_entry_identity(RRDHOST_ACQUIRED *entry, STRING **name, uint8_t (*cloud_id)[16]) {
    rrd_rdlock();
    RRDHOST *host = rrdhost_of_entry_unsafe(entry);
    if(host) {
        *name = nd_agent_host_name(host);
        nd_agent_host_cloud_id(host, cloud_id);
    }
    rrd_rdunlock();
    return host != NULL;
}

nd_agent_host_pin_t nd_agent_host_pin(RRDHOST_ACQUIRED *entry, RRDHOST **host) {
    rrd_rdlock();
    RRDHOST *current = rrdhost_of_entry_unsafe(entry);
    nd_agent_host_pin_t result = current ? rrdhost_pin_unsafe(current, host) : ND_AGENT_HOST_PIN_GONE;
    rrd_rdunlock();
    return result;
}

nd_agent_host_pin_t nd_agent_host_pin_by_id(const uint8_t (*id)[16], nd_agent_id_of_t whose, RRDHOST **host) {
    nd_uuid_t wanted;
    memcpy(wanted, id, sizeof(wanted));
    nd_agent_host_pin_t result = ND_AGENT_HOST_PIN_GONE;

    RRDHOST *each;
    rrd_rdlock();
    rrdhost_foreach_read(each) {
        const ND_UUID *its = whose == ND_AGENT_ID_OF_CLOUD ? &each->node_id : &each->host_id;
        if(!uuid_eq(its->uuid, wanted))
            continue;

        result = rrdhost_pin_unsafe(each, host);
        if(result == ND_AGENT_HOST_PIN_PINNED)
            break;
    }
    rrd_rdunlock();
    return result;
}

RRDHOST *nd_agent_host_own(void) {
    return localhost;
}

void nd_agent_host_unpin(RRDHOST *host) {
    rrdhost_pin_release(host);
}

const char *nd_agent_host_guid(const RRDHOST *host) {
    return host->machine_guid;
}

STRING *nd_agent_host_name(RRDHOST *host) {
    RRDHOST_IDENTITY identity = rrdhost_identity_acquire(host);
    STRING *name = string_dup(identity.hostname);
    rrdhost_identity_release(&identity);
    return name;
}

size_t nd_agent_host_labels(RRDHOST *host, STRING **pairs, size_t capacity) {
    return rrdlabels_pairs_dup(host->rrdlabels, pairs, capacity);
}

STRING *nd_agent_host_registry_name(RRDHOST *host) {
    RRDHOST_METADATA_IDENTITY identity = rrdhost_metadata_identity_acquire(host);
    STRING *name = string_dup(identity.registry_hostname);
    rrdhost_metadata_identity_release(&identity);
    return name;
}

nd_agent_host_contexts_t nd_agent_host_contexts(const RRDHOST *host) {
    switch(__atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE)) {
        case RRD_CONTEXT_LOAD_COMPLETE:
            return ND_AGENT_HOST_CONTEXTS_LOADED;

        case RRD_CONTEXT_LOAD_UNAVAILABLE:
            return ND_AGENT_HOST_CONTEXTS_FAILED;

        case RRD_CONTEXT_LOAD_UNLOADED:
        case RRD_CONTEXT_LOAD_LOADING:
            break;
    }
    return ND_AGENT_HOST_CONTEXTS_LOADING;
}

bool nd_agent_host_is_collected(const RRDHOST *host) {
    return rrdhost_flag_check(host, RRDHOST_FLAG_COLLECTOR_ONLINE);
}

bool nd_agent_host_is_online(RRDHOST *host) {
    return nd_agent_host_is_collected(host) && !rrdhost_flag_check(host, RRDHOST_FLAG_ORPHAN) &&
           rrdhost_ingestion_status(host) == RRDHOST_INGEST_STATUS_ONLINE;
}

int64_t nd_agent_host_online_since(RRDHOST *host) {
    if(rrdhost_is_local(host))
        return netdata_start_time;

    rrdhost_receiver_lock(host);
    time_t connected = host->stream.rcv.status.last_connected;
    rrdhost_receiver_unlock(host);
    return connected;
}

void nd_agent_host_cloud_id(const RRDHOST *host, uint8_t (*id)[16]) {
    memcpy(id, host->node_id.uuid, sizeof(*id));
}

bool nd_agent_host_is_archived(const RRDHOST *host) {
    return rrdhost_flag_check(host, RRDHOST_FLAG_ARCHIVED);
}

STRING *nd_agent_host_timezone(RRDHOST *host, int32_t *utc_offset) {
    RRDHOST_TZ tz = rrdhost_tz_get(host);
    STRING *name = string_strdupz(tz.abbrev_timezone);
    *utc_offset = tz.utc_offset;
    rrdhost_tz_free(&tz);
    return name;
}

bool nd_agent_host_variable(RRDHOST *host, nd_agent_bytes_t name, double *value) {
    CLEAN_STRING *variable = nd_string_of(name);
    return rrdvar_get_custom_host_variable_value(host, variable, value);
}
