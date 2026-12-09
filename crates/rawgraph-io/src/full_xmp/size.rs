use super::xml::{local_name, serialize, Element, Node, DC, LR, RDF};
use super::Xmp;

pub(crate) struct Packet {
    pub bytes: Option<Vec<u8>>,
    pub dropped: usize,
}

impl Xmp {
    pub(crate) fn packet(&self, keywords: &[String], iptc: Option<&crate::full_iptc::Iptc>, limit: usize) -> Packet {
        let mut merged = self.clone();
        if let Some(iptc) = iptc { merged.merge_iptc(iptc); }
        merged.merge_keywords(keywords);
        let Some(mut root) = merged.root else { return Packet { bytes: None, dropped: 0 } };
        let mut bytes = serialize(&root);
        let mut dropped = 0;
        if bytes.len() > limit {
            dropped = shrink(&mut root, bytes.len() - limit);
            bytes = serialize(&root);
        }
        // Empty RDF wrappers have no metadata. An oversized wrapper can still contain namespace
        // declarations after pruning; omit it rather than producing an invalid APP1 segment.
        let fits = bytes.len() <= limit;
        let has_properties = super::rdf_root(&mut root).is_some_and(|rdf| rdf.body.iter().any(|n| {
            matches!(n, Node::Element(e) if !e.is(RDF, "Description") || e.body.iter().any(|p| matches!(p, Node::Element(_)))
                || e.attributes.iter().any(|a| !a.declaration() && a.ns != RDF))
        }));
        Packet { bytes: (fits && has_properties).then_some(bytes), dropped: dropped + usize::from(!fits) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind { Child, Attribute }

fn essential(ns: &str, name: &str) -> bool {
    (ns == DC && matches!(local_name(name), "subject" | "title" | "description" | "creator" | "rights"))
        || (ns == LR && local_name(name) == "hierarchicalSubject")
}

fn shrink(root: &mut Element, mut excess: usize) -> usize {
    let Some(rdf) = super::rdf_root(root) else { return 0 };
    let mut candidates = Vec::new();
    for (i, node) in rdf.body.iter().enumerate() {
        let Node::Element(desc) = node else { continue };
        for (j, prop) in desc.body.iter().enumerate() {
            if let Node::Element(p) = prop {
                candidates.push((essential(&p.ns, &p.name), std::cmp::Reverse(serialize(p).len()), i, Kind::Child, j));
            }
        }
        for (j, a) in desc.attributes.iter().enumerate() {
            if !a.declaration() && a.ns != RDF {
                candidates.push((essential(&a.ns, &a.name), std::cmp::Reverse(a.name.len() + a.raw.len() + 4), i, Kind::Attribute, j));
            }
        }
    }
    candidates.sort_unstable();
    let mut removed = std::collections::BTreeSet::new();
    for (_, std::cmp::Reverse(size), i, kind, j) in candidates {
        if excess == 0 { break; }
        removed.insert((i, kind, j));
        excess = excess.saturating_sub(size);
    }
    for (i, n) in rdf.body.iter_mut().enumerate() {
        if let Node::Element(e) = n {
            retain_indexed(&mut e.body, |j| !removed.contains(&(i, Kind::Child, j)));
            retain_indexed(&mut e.attributes, |j| !removed.contains(&(i, Kind::Attribute, j)));
        }
    }
    removed.len()
}

fn retain_indexed<T>(values: &mut Vec<T>, mut keep: impl FnMut(usize) -> bool) {
    let mut i = 0;
    values.retain(|_| {
        let retained = keep(i);
        i += 1;
        retained
    });
}
