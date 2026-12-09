use rawgraph_core::keywords::{keyword_leaf, normalize_keywords, KEYWORD_SEPARATOR};

use crate::full_iptc::Iptc;

use super::value::{self, Shape};
use super::xml::{local_name, Element, Node, DC, IPTC, LR, PS, RDF};
use super::{property, Xmp};

struct Mapping(u8, &'static str, &'static str, Shape);
const MAPPINGS: &[Mapping] = &[
    Mapping(5, "dc:title", DC, Shape::Alt),
    Mapping(25, "dc:subject", DC, Shape::Bag),
    Mapping(40, "photoshop:Instructions", PS, Shape::Text),
    Mapping(55, "photoshop:DateCreated", PS, Shape::Text),
    Mapping(80, "dc:creator", DC, Shape::Seq),
    Mapping(85, "photoshop:AuthorsPosition", PS, Shape::Text),
    Mapping(90, "photoshop:City", PS, Shape::Text),
    Mapping(92, "Iptc4xmpCore:Location", IPTC, Shape::Text),
    Mapping(95, "photoshop:State", PS, Shape::Text),
    Mapping(100, "Iptc4xmpCore:CountryCode", IPTC, Shape::Text),
    Mapping(101, "photoshop:Country", PS, Shape::Text),
    Mapping(105, "photoshop:Headline", PS, Shape::Text),
    Mapping(110, "photoshop:Credit", PS, Shape::Text),
    Mapping(115, "photoshop:Source", PS, Shape::Text),
    Mapping(116, "dc:rights", DC, Shape::Alt),
    Mapping(120, "dc:description", DC, Shape::Alt),
    Mapping(122, "photoshop:CaptionWriter", PS, Shape::Text),
];

impl Xmp {
    pub(super) fn merge_keywords(&mut self, keywords: &[String]) {
        let keywords = normalize_keywords(keywords);
        if keywords.is_empty() { return; }
        let leaves = normalize_keywords(keywords.iter().map(|k| keyword_leaf(k)));
        let paths: Vec<_> = keywords.into_iter().filter(|k| k.contains(KEYWORD_SEPARATOR)).collect();
        for (name, ns, items) in [("dc:subject", DC, leaves), ("lr:hierarchicalSubject", LR, paths)] {
            if self.excluded.contains(name) { continue; }
            if let Some(root) = self.root.as_mut() { property_in(root, ns, name, true); }
            if !items.is_empty() { self.add_values(name, ns, Shape::Bag, &items); }
        }
    }

    pub(super) fn merge_iptc(&mut self, iptc: &Iptc) {
        let mut carried = std::collections::BTreeSet::new();
        for &Mapping(id, name, ns, shape) in MAPPINGS {
            if self.excluded.contains(name) || self.root.as_mut().is_some_and(|root| property_in(root, ns, name, false)) { continue; }
            let items: Vec<_> = iptc.0.iter().filter(|f| f.record == 2 && f.number == id).map(|f| {
                let text = f.text();
                if id == 55 && text.len() == 8 && text.bytes().all(|b| b.is_ascii_digit()) {
                    format!("{}-{}-{}", &text[..4], &text[4..6], &text[6..])
                } else { text }
            }).collect();
            if !items.is_empty() {
                carried.insert(id);
                self.add_values(name, ns, shape, &items);
            }
        }
        // Unmapped IIM datasets, duplicate scalar values and any mapped field that already has
        // a native XMP property still need a home. Keep their dataset IDs and exact binary bytes.
        let mut first = std::collections::BTreeSet::new();
        let remaining: Vec<_> = iptc.0.iter().filter(|f| {
            if (f.record, f.number) == (1, 90) { return false; }
            if f.record != 2 || !carried.contains(&f.number) { return true; }
            let single = MAPPINGS.iter().any(|m| m.0 == f.number && matches!(m.3, Shape::Text | Shape::Alt));
            single && !first.insert(f.number)
        }).map(crate::full_iptc::Dataset::xmp_value).collect();
        if !remaining.is_empty() && !self.excluded.contains("rawgraph:IimDatasets") {
            self.add_values("rawgraph:IimDatasets", "https://rawgraph.org/ns/metadata/1.0/", Shape::Bag, &remaining);
        }
    }

    fn add_values(&mut self, name: &str, ns: &str, shape: Shape, items: &[String]) {
        let mut prop = property(name, ns);
        value::values(&mut prop, shape, if matches!(shape, Shape::Alt) { &items[..1] } else { items });
        self.insert(prop);
    }
}

// Only direct children/attributes of top-level RDF descriptions describe the exported image.
fn property_in(node: &mut Element, ns: &str, name: &str, remove: bool) -> bool {
    if let Some(rdf) = super::rdf_root(node) {
        let mut found = false;
        let name = local_name(name);
        for child in &mut rdf.body {
            let Node::Element(desc) = child else { continue };
            if !desc.is(RDF, "Description") { continue; }
            desc.attributes.retain(|a| {
                let matches = a.ns == ns && local_name(&a.name) == name;
                found |= matches;
                !remove || !matches
            });
            desc.body.retain(|n| {
                let matches = matches!(n, Node::Element(e) if e.is(ns, name));
                found |= matches;
                !remove || !matches
            });
        }
        found
    } else { false }
}
