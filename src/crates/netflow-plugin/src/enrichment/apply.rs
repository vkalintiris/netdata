use super::*;
mod context;
mod metadata;
mod resolve;
mod write;

use context::EnrichmentContext;

impl FlowEnricher {
    /// Enrich a `FlowRecord` in place.
    /// Returns false only when a classifier rejects the exporter or an interface.
    pub(crate) fn enrich_record(&mut self, rec: &mut FlowRecord) -> bool {
        let Some(exporter_ip) = rec.exporter_ip else {
            return true;
        };
        let exporter_ip_str = exporter_ip.to_string();
        let mut context = EnrichmentContext::new(
            if rec.exporter_name.is_empty() {
                exporter_ip_str.clone()
            } else {
                rec.exporter_name.clone()
            },
            rec.in_if,
            rec.out_if,
            rec.src_vlan,
            rec.dst_vlan,
        );

        self.apply_static_metadata(exporter_ip, &mut context);
        self.apply_sampling_rate_record(exporter_ip, rec);
        if !self.classify_context(&exporter_ip_str, &mut context) {
            return false;
        }

        let resolved = self.resolve_flow_context(
            exporter_ip,
            rec.src_addr,
            rec.dst_addr,
            rec.next_hop,
            rec.src_mask,
            rec.dst_mask,
            rec.src_as,
            rec.dst_as,
        );
        self.write_record(rec, context, resolved);

        true
    }
}
