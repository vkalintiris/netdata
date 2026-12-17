use std::collections::BTreeMap;

use super::*;

fn node(
    kind: sfst::ValueKind,
    parent: Option<(u32, &str)>,
    tier: Option<sfst::FieldTier>,
) -> sfst::SchemaNode {
    sfst::SchemaNode {
        kind,
        edge: parent.map(|(parent, step)| sfst::SchemaEdge {
            parent,
            step: match step {
                "[]" => sfst::Step::ArrayElem,
                name => sfst::Step::Field(name.to_string()),
            },
        }),
        leaf: tier.map(|tier| sfst::LeafStats {
            cardinality: 3,
            tier,
        }),
    }
}

// The names of a tree read in one walk are what its field table and leaf
// kinds say: nested maps, arrays of values and of maps, a path with two
// kinds of two tiers, a container that is also a leaf, a leaf without
// stats.
#[test]
fn a_trees_names_are_its_field_table_with_the_kinds_of_its_leaves() {
    use sfst::FieldTier::{High, Low, Mid};
    use sfst::ValueKind::{Array, Double, EmptyArray, Int, Kvlist, Str};
    let tree = sfst::SchemaTree::from_nodes(vec![
        node(Kvlist, None, None),
        // 1: attributes
        node(Kvlist, Some((0, "attributes")), None),
        // 2, 3: attributes.code as an integer and as text
        node(Int, Some((1, "code")), Some(Low)),
        node(Str, Some((1, "code")), Some(Mid)),
        // 4, 5: attributes.tags[]
        node(Array, Some((1, "tags")), None),
        node(Str, Some((4, "[]")), Some(High)),
        // 6, 7: attributes.list[].x
        node(Array, Some((1, "list")), None),
        node(Kvlist, Some((6, "[]")), None),
        node(Double, Some((7, "x")), Some(Low)),
        // 9: attributes.tags as an empty array too
        node(EmptyArray, Some((1, "tags")), Some(Low)),
        // 10: body, a leaf without stats
        node(Str, Some((0, "body")), None),
        // 11: severity_text
        node(Str, Some((0, "severity_text")), Some(Low)),
    ]);

    let mut names = FileNames::default();
    names.add_tree(&tree);
    let mut got: Vec<(String, sfst::FieldTier, sfst::ValueKinds)> = Vec::new();
    for found in &names.found {
        got.push((names.name(found).to_string(), found.tier, found.kinds));
    }
    got.sort_by(|a, b| a.0.cmp(&b.0));

    let kinds: std::collections::HashMap<String, sfst::ValueKinds> =
        tree.derive_leaf_kinds().into_iter().collect();
    let mut expected: BTreeMap<String, (sfst::FieldTier, sfst::ValueKinds)> = BTreeMap::new();
    for field in tree.derive_field_table().iter() {
        let entry = expected
            .entry(field.name.clone())
            .or_insert((field.tier, sfst::ValueKinds::default()));
        entry.0 = entry.0.max(field.tier);
        entry.1 = entry.1.union(kinds[&field.name]);
    }
    let mut want = Vec::new();
    for (name, (tier, kinds)) in expected {
        want.push((name, tier, kinds));
    }
    assert_eq!(got, want);
    assert_eq!(
        got.iter().map(|g| g.0.as_str()).collect::<Vec<_>>(),
        vec![
            "attributes.code",
            "attributes.list[].x",
            "attributes.tags",
            "attributes.tags[]",
            "severity_text"
        ]
    );
}
