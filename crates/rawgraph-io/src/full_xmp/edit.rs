use rawgraph_core::{FieldEdit, MetaEdits};

use super::value::{self, Shape};
use super::xml::{local_name, Attr, Element, Node, RDF};

fn output_owned(ns: &str, name: &str) -> bool {
    ns == "http://ns.adobe.com/camera-raw-settings/1.0/" || name.starts_with("crs:")
        || matches!((ns, local_name(name)),
            ("http://ns.adobe.com/tiff/1.0/", "ImageWidth" | "ImageLength" | "Orientation") |
            ("http://ns.adobe.com/exif/1.0/", "PixelXDimension" | "PixelYDimension"))
        || matches!(name, "tiff:ImageWidth" | "tiff:ImageLength" | "tiff:Orientation" | "exif:PixelXDimension" | "exif:PixelYDimension")
}

fn structural(e: &Element) -> bool {
    e.is(RDF, "RDF") || e.is(RDF, "Description") || e.ns == "adobe:ns:meta/"
        || matches!(e.name.as_str(), "rdf:RDF" | "rdf:Description" | "x:xmpmeta")
}

fn syntax(a: &Attr) -> bool {
    a.declaration() || (a.ns == RDF && matches!(local_name(&a.name), "about" | "nodeID" | "ID" | "parseType"))
}

impl super::Xmp {
    pub(crate) fn apply(&mut self, edits: &MetaEdits, resolve: &mut impl FnMut(&str) -> String, warnings: &mut Vec<String>) {
        for (key, action) in edits.fields.iter().filter(|(k, _)| k.group == "XMP") {
            let name = property_name(&key.name);
            if matches!(action, FieldEdit::Exclude) { self.excluded.insert(name.to_owned()); }
            else { self.excluded.remove(name); }
            let action = match action {
                FieldEdit::Set(text) => FieldEdit::Set(resolve(text)),
                FieldEdit::Exclude => FieldEdit::Exclude,
            };
            if let Some(root) = self.root.as_mut() {
                let path = root.name.clone();
                if apply(root, &path, &key.name, &action) { continue; }
            }
            if matches!(action, FieldEdit::Set(_)) && !self.add_missing(&key.name, &action) {
                warnings.push(format!("XMP {} could not be set (unknown path or output-owned property)", key.name));
            }
        }
        if let Some(root) = self.root.as_mut() {
            let path = root.name.clone();
            prune(root, &path, edits);
        }
    }
}

pub(super) fn property_name(path: &str) -> &str {
    let mut parts = path.rsplit('/');
    let name = parts.next().unwrap_or(path).trim_start_matches('@');
    if local_name(name) == "li" && parts.next().is_some_and(|s| matches!(local_name(s), "Alt" | "Bag" | "Seq")) {
        parts.next().unwrap_or(name)
    } else {
        name
    }
}

fn matches(key: &str, path: &str, name: &str) -> bool { key == path || key == name }

fn apply(node: &mut Element, path: &str, key: &str, action: &FieldEdit) -> bool {
    let mut found = false;
    node.attributes.retain_mut(|a| {
        if a.declaration() || !(key == format!("{}/@{}", node.name, a.name) || key == format!("{path}/@{}", a.name)) {
            return true;
        }
        found = true;
        match action {
            FieldEdit::Exclude => false,
            FieldEdit::Set(text) => { a.raw = Attr::new(&a.name, &a.ns, text).raw; true }
        }
    });
    node.body.retain_mut(|child| {
        let Node::Element(child) = child else { return true };
        let path = format!("{path}/{}", child.name);
        let shape = value::shape(child);
        // Older inspector keys identify the items of the array, not the owning property.
        let list_item = shape.is_some() && child.body.iter().any(|n| match n {
            Node::Element(list) => list.body.iter().any(|n| match n {
                Node::Element(li) => li.is(RDF, "li") && key == format!("{path}/{}/{}", list.name, li.name),
                _ => false,
            }),
            _ => false,
        });
        if !structural(child) && (list_item || matches(key, &path, &child.name)) {
            found = true;
            match action {
                FieldEdit::Exclude => false,
                FieldEdit::Set(text) => { value::set(child, text, shape.unwrap_or(Shape::Text)); true }
            }
        } else {
            found |= apply(child, &path, key, action);
            true
        }
    });
    found
}

// A strip-all node preserves RDF scaffolding and the ancestors of any explicitly set leaf.
fn prune(node: &mut Element, path: &str, edits: &MetaEdits) -> bool {
    node.attributes.retain(|a| {
        !output_owned(&a.ns, &a.name) && (!edits.strip_all || syntax(a) || edits.fields.iter().any(|(key, action)| {
            key.group == "XMP" && matches!(action, FieldEdit::Set(_))
                && (key.name == format!("{}/@{}", node.name, a.name) || key.name == format!("{path}/@{}", a.name))
        }))
    });
    node.body.retain_mut(|n| {
        let Node::Element(e) = n else { return true };
        if output_owned(&e.ns, &e.name) { return false; }
        let next = format!("{path}/{}", e.name);
        let is_set = edits.fields.iter().any(|(k, a)| {
            k.group == "XMP" && matches!(a, FieldEdit::Set(_)) && (matches(&k.name, &next, &e.name)
                || (value::shape(e).is_some() && k.name.strip_prefix(&next).is_some_and(|s| s.ends_with(":li"))))
        });
        if is_set {
            prune(e, &next, &MetaEdits::default());
            true
        } else {
            prune(e, &next, edits)
        }
    });
    !edits.strip_all || structural(node) || node.attributes.iter().any(|a| !syntax(a))
        || node.body.iter().any(|n| matches!(n, Node::Element(_)))
}
