//! Source RDF/XML and per-property Metadata node edits. The legacy keyword-only writer is separate.
use std::{fs::File, io::Read, path::Path};

mod edit;
mod merge;
mod size;
mod value;
mod xml;
#[cfg(test)]
mod tests;

use value::Shape;
use xml::{Attr, Element, Node, DC, LR, PS, RDF};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Xmp {
    root: Option<Element>,
    // Qualified property names explicitly excluded by a node must not be reintroduced by a merge.
    excluded: std::collections::BTreeSet<String>,
    unreadable: bool,
}

fn blank() -> Element {
    let mut root = Element::new("x:xmpmeta", "adobe:ns:meta/");
    root.attributes.push(Attr::new("xmlns:x", "", "adobe:ns:meta/"));
    let mut rdf = Element::new("rdf:RDF", RDF);
    rdf.attributes.push(Attr::new("xmlns:rdf", "", RDF));
    root.push(rdf);
    root
}

impl Xmp {
    pub(crate) fn read(path: &Path) -> Self {
        let packet = crate::read_xmp_packet(path).or_else(|| {
            crate::inspect_metadata::xmp_sidecars(path).into_iter().find_map(|p| {
                let mut bytes = Vec::new();
                File::open(p).ok()?.take(crate::inspect_metadata::MAX_SIDECAR + 1).read_to_end(&mut bytes).ok()?;
                if bytes.len() as u64 > crate::inspect_metadata::MAX_SIDECAR { return None; }
                String::from_utf8(bytes).ok().filter(|s| !s.trim().is_empty())
            })
        });
        packet.map_or_else(Self::default, |p| Self::parse(&p))
    }

    fn parse(packet: &str) -> Self {
        let mut root = xml::parse(packet);
        if root.as_mut().and_then(rdf_root).is_none() { root = None; }
        Self { unreadable: root.is_none(), root, ..Self::default() }
    }

    pub(crate) fn unreadable(&self) -> bool { self.unreadable }

    fn add_missing(&mut self, path: &str, action: &rawgraph_core::FieldEdit) -> bool {
        let rawgraph_core::FieldEdit::Set(text) = action else { return false };
        let name = edit::property_name(path);
        let (ns, shape) = match name {
            "dc:title" | "dc:description" | "dc:rights" => (DC, Shape::Alt),
            "dc:creator" => (DC, Shape::Seq),
            "dc:subject" => (DC, Shape::Bag),
            "lr:hierarchicalSubject" => (LR, Shape::Bag),
            "photoshop:City" | "photoshop:State" | "photoshop:Country" | "photoshop:Headline"
                | "photoshop:Credit" | "photoshop:Source" | "photoshop:Instructions" | "photoshop:DateCreated" => (PS, Shape::Text),
            _ => return false,
        };
        let mut element = property(name, ns);
        value::set(&mut element, text, shape);
        self.insert(element);
        true
    }

    fn insert(&mut self, prop: Element) {
        let root = self.root.get_or_insert_with(blank);
        if let Some(rdf) = rdf_root(root) {
            if let Some(desc) = rdf.body.iter_mut().find_map(|n| match n {
                Node::Element(e) if e.is(RDF, "Description") && e.attributes.iter().any(|a| {
                    a.ns == RDF && xml::local_name(&a.name) == "about" && a.raw.is_empty()
                }) => Some(e),
                _ => None,
            }) { desc.push(prop); }
            else {
                let mut desc = Element::new("rdf:Description", RDF);
                desc.attributes.extend([Attr::new("xmlns:rdf", "", RDF), Attr::new("rdf:about", RDF, "")]);
                desc.push(prop);
                rdf.push(desc);
            }
        } else {
            *root = blank();
            self.insert(prop);
        }
    }
}

fn property(name: &str, ns: &str) -> Element {
    let mut e = Element::new(name, ns);
    if let Some((prefix, _)) = name.split_once(':') {
        e.attributes.push(Attr::new(&format!("xmlns:{prefix}"), "", ns));
    }
    e
}

fn rdf_root(root: &mut Element) -> Option<&mut Element> {
    if root.is(RDF, "RDF") { return Some(root); }
    root.body.iter_mut().find_map(|n| match n {
        Node::Element(e) => rdf_root(e),
        _ => None,
    })
}
