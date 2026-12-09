use super::xml::{Attr, Element, Node, RDF};

#[derive(Clone, Copy)]
pub(super) enum Shape { Text, Bag, Seq, Alt }

pub(super) fn values(node: &mut Element, shape: Shape, items: &[String]) {
    match shape {
        Shape::Text => {
            if let Some(first) = items.first() { node.set_text(first); }
        }
        Shape::Bag | Shape::Seq | Shape::Alt => {
            let kind = match shape { Shape::Bag => "rdf:Bag", Shape::Seq => "rdf:Seq", _ => "rdf:Alt" };
            let mut list = Element::new(kind, RDF);
            for item in items {
                let mut li = Element::new("rdf:li", RDF);
                if matches!(shape, Shape::Alt) {
                    li.attributes.push(Attr::new("xml:lang", "http://www.w3.org/XML/1998/namespace", "x-default"));
                }
                li.set_text(item);
                list.push(li);
            }
            node.attributes.retain(|a| a.declaration() && a.name != "xmlns:rdf");
            node.attributes.push(Attr::new("xmlns:rdf", "", RDF));
            node.body = vec![Node::Element(list)];
        }
    }
}

pub(super) fn shape(node: &Element) -> Option<Shape> {
    node.body.iter().find_map(|n| match n {
        Node::Element(e) if e.is(RDF, "Bag") => Some(Shape::Bag),
        Node::Element(e) if e.is(RDF, "Seq") => Some(Shape::Seq),
        Node::Element(e) if e.is(RDF, "Alt") => Some(Shape::Alt),
        _ => None,
    })
}

pub(super) fn set(node: &mut Element, value: &str, list: Shape) {
    let items = match list {
        Shape::Bag | Shape::Seq => value.split(',').map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned).collect(),
        _ => vec![value.to_owned()],
    };
    values(node, list, &items);
}
