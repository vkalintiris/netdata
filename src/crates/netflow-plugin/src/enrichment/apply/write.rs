use super::context::{EnrichmentContext, ResolvedFlowContext};
use super::*;

impl FlowEnricher {
    pub(super) fn write_record(
        &self,
        rec: &mut FlowRecord,
        context: EnrichmentContext,
        resolved: ResolvedFlowContext,
    ) {
        rec.src_mask = resolved.source_mask;
        rec.dst_mask = resolved.dest_mask;
        rec.src_as = resolved.source_as;
        rec.dst_as = resolved.dest_as;
        rec.next_hop = resolved.next_hop;

        write_network_attributes_record_src(rec, resolved.source_network.as_ref());
        write_network_attributes_record_dst(rec, resolved.dest_network.as_ref());

        if let Some(dest_routing) = resolved.dest_routing {
            append_u32_csv(&mut rec.dst_as_path, &dest_routing.as_path);
            append_u32_csv(&mut rec.dst_communities, &dest_routing.communities);
            append_large_communities_csv(
                &mut rec.dst_large_communities,
                &dest_routing.large_communities,
            );
        }

        rec.exporter_name = context.exporter_name;
        rec.exporter_group = context.exporter_classification.group;
        rec.exporter_role = context.exporter_classification.role;
        rec.exporter_site = context.exporter_classification.site;
        rec.exporter_region = context.exporter_classification.region;
        rec.exporter_tenant = context.exporter_classification.tenant;

        rec.in_if_name = context.in_classification.name;
        rec.in_if_description = context.in_classification.description;
        if context.in_interface.speed > 0 {
            rec.set_in_if_speed(context.in_interface.speed);
        } else {
            rec.clear_in_if_speed();
        }
        rec.in_if_provider = context.in_classification.provider;
        rec.in_if_connectivity = context.in_classification.connectivity;
        if context.in_classification.boundary != 0 {
            rec.set_in_if_boundary(context.in_classification.boundary);
        } else {
            rec.clear_in_if_boundary();
        }

        rec.out_if_name = context.out_classification.name;
        rec.out_if_description = context.out_classification.description;
        if context.out_interface.speed > 0 {
            rec.set_out_if_speed(context.out_interface.speed);
        } else {
            rec.clear_out_if_speed();
        }
        rec.out_if_provider = context.out_classification.provider;
        rec.out_if_connectivity = context.out_classification.connectivity;
        if context.out_classification.boundary != 0 {
            rec.set_out_if_boundary(context.out_classification.boundary);
        } else {
            rec.clear_out_if_boundary();
        }
    }
}
