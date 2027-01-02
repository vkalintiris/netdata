use super::*;

fn cloned_attr_field(
    attrs: Option<&NetworkAttributes>,
    select: impl FnOnce(&NetworkAttributes) -> &String,
) -> String {
    attrs.map(|attrs| select(attrs).clone()).unwrap_or_default()
}

pub(crate) fn write_network_attributes_record_src(
    rec: &mut FlowRecord,
    attrs: Option<&NetworkAttributes>,
) {
    rec.src_as_name = effective_as_name(attrs, rec.src_as);
    rec.src_net_name = cloned_attr_field(attrs, |attrs| &attrs.name);
    rec.src_net_role = cloned_attr_field(attrs, |attrs| &attrs.role);
    rec.src_net_site = cloned_attr_field(attrs, |attrs| &attrs.site);
    rec.src_net_region = cloned_attr_field(attrs, |attrs| &attrs.region);
    rec.src_net_tenant = cloned_attr_field(attrs, |attrs| &attrs.tenant);
    rec.src_country = cloned_attr_field(attrs, |attrs| &attrs.country);
    rec.src_geo_city = cloned_attr_field(attrs, |attrs| &attrs.city);
    rec.src_geo_state = cloned_attr_field(attrs, |attrs| &attrs.state);
    rec.src_geo_latitude = cloned_attr_field(attrs, |attrs| &attrs.latitude);
    rec.src_geo_longitude = cloned_attr_field(attrs, |attrs| &attrs.longitude);
}

pub(crate) fn write_network_attributes_record_dst(
    rec: &mut FlowRecord,
    attrs: Option<&NetworkAttributes>,
) {
    rec.dst_as_name = effective_as_name(attrs, rec.dst_as);
    rec.dst_net_name = cloned_attr_field(attrs, |attrs| &attrs.name);
    rec.dst_net_role = cloned_attr_field(attrs, |attrs| &attrs.role);
    rec.dst_net_site = cloned_attr_field(attrs, |attrs| &attrs.site);
    rec.dst_net_region = cloned_attr_field(attrs, |attrs| &attrs.region);
    rec.dst_net_tenant = cloned_attr_field(attrs, |attrs| &attrs.tenant);
    rec.dst_country = cloned_attr_field(attrs, |attrs| &attrs.country);
    rec.dst_geo_city = cloned_attr_field(attrs, |attrs| &attrs.city);
    rec.dst_geo_state = cloned_attr_field(attrs, |attrs| &attrs.state);
    rec.dst_geo_latitude = cloned_attr_field(attrs, |attrs| &attrs.latitude);
    rec.dst_geo_longitude = cloned_attr_field(attrs, |attrs| &attrs.longitude);
}
