use quick_xml::{events::{attributes::Attribute, BytesStart, BytesText, Event}, name::QName, Reader, Writer};

pub(super) const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub(super) const DC: &str = "http://purl.org/dc/elements/1.1/";
pub(super) const LR: &str = "http://ns.adobe.com/lightroom/1.0/";
pub(super) const PS: &str = "http://ns.adobe.com/photoshop/1.0/";
pub(super) const IPTC: &str = "http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Element {
    pub name: String,
    pub ns: String,
    pub attributes: Vec<Attr>,
    pub body: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Attr {
    pub name: String,
    pub ns: String,
    // Already XML-escaped, exactly as received for unedited attributes.
    pub raw: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Node {
    Element(Element),
    Raw(Event<'static>),
}

impl Attr {
    pub fn new(name: &str, ns: &str, value: &str) -> Self {
        let raw = quick_xml::escape::escape(value).as_bytes().to_vec();
        Self { name: name.into(), ns: ns.into(), raw }
    }

    pub fn declaration(&self) -> bool {
        self.name == "xmlns" || self.name.starts_with("xmlns:")
    }
}

impl Element {
    pub fn new(name: &str, ns: &str) -> Self {
        Self { name: name.into(), ns: ns.into(), attributes: Vec::new(), body: Vec::new() }
    }

    pub fn is(&self, ns: &str, local: &str) -> bool {
        self.ns == ns && local_name(&self.name) == local
    }

    pub fn set_text(&mut self, text: &str) {
        self.body = vec![Node::Raw(Event::Text(BytesText::new(text).into_owned()))];
        self.attributes.retain(|a| !(a.ns == RDF && local_name(&a.name) == "resource"));
    }

    pub fn push(&mut self, node: Element) { self.body.push(Node::Element(node)); }

    fn write(&self, writer: &mut Writer<Vec<u8>>) -> std::io::Result<()> {
        let mut start = BytesStart::new(self.name.as_str());
        for a in &self.attributes {
            let value = if a.raw.contains(&b'"') {
                // The input may use single quotes around a raw double quote; the writer uses double quotes.
                String::from_utf8_lossy(&a.raw).replace('"', "&quot;").into_bytes().into()
            } else {
                a.raw.as_slice().into()
            };
            start.push_attribute(Attribute { key: QName(a.name.as_bytes()), value });
        }
        if self.body.is_empty() { return writer.write_event(Event::Empty(start)); }
        writer.write_event(Event::Start(start.borrow()))?;
        for node in &self.body {
            match node {
                Node::Element(e) => e.write(writer)?,
                Node::Raw(event) => writer.write_event(event.borrow())?,
            }
        }
        writer.write_event(Event::End(start.to_end()))
    }
}

pub(super) fn serialize(root: &Element) -> Vec<u8> {
    let mut writer = Writer::new(Vec::new());
    // Writes to Vec cannot return I/O errors.
    root.write(&mut writer).expect("write XMP to Vec");
    writer.into_inner()
}

pub(super) fn local_name(name: &str) -> &str { name.rsplit(':').next().unwrap_or(name) }

fn prefix(name: &str) -> &str { name.split_once(':').map_or("", |(p, _)| p) }

fn namespace(name: &str, attribute: bool, declarations: &[Attr], stack: &[Element]) -> String {
    let p = prefix(name);
    if attribute && p.is_empty() { return String::new(); }
    let decl = if p.is_empty() { "xmlns".to_owned() } else { format!("xmlns:{p}") };
    let declared = declarations.iter().chain(stack.iter().rev().flat_map(|e| &e.attributes))
        .find(|a| a.name == decl)
        .and_then(|a| quick_xml::escape::unescape(std::str::from_utf8(&a.raw).ok()?).ok());
    declared.map_or_else(|| if p == "xml" { "http://www.w3.org/XML/1998/namespace".into() } else { String::new() }, |s| s.into_owned())
}

fn read_start(e: &BytesStart<'_>, stack: &[Element]) -> Option<Element> {
    let name = std::str::from_utf8(e.name().as_ref()).ok()?.to_owned();
    let mut attrs = Vec::new();
    for a in e.attributes() {
        let a = a.ok()?;
        attrs.push(Attr { name: std::str::from_utf8(a.key.as_ref()).ok()?.into(), ns: String::new(), raw: a.value.into_owned() });
    }
    let mut node = Element::new(&name, &namespace(&name, false, &attrs, stack));
    for mut a in attrs.iter().cloned() {
        // Namespace declarations are resolved against the original list, including later attributes.
        if !a.declaration() { a.ns = namespace(&a.name, true, &attrs, stack); }
        node.attributes.push(a);
    }
    Some(node)
}

pub(super) fn parse(text: &str) -> Option<Element> {
    let mut r = Reader::from_str(text);
    let mut stack = Vec::new();
    let mut root = None;
    loop {
        let closed = match r.read_event().ok()? {
            Event::Start(e) if stack.len() < 64 => { stack.push(read_start(&e, &stack)?); continue; }
            Event::Empty(e) if stack.len() < 64 => read_start(&e, &stack)?,
            Event::End(_) => stack.pop()?,
            Event::Eof if stack.is_empty() => return root,
            Event::DocType(_) | Event::Start(_) | Event::Empty(_) | Event::Eof => return None,
            event => {
                if let Some(parent) = stack.last_mut() { parent.body.push(Node::Raw(event.into_owned())); }
                continue;
            }
        };
        if let Some(parent) = stack.last_mut() { parent.push(closed); }
        else if root.replace(closed).is_some() { return None; }
    }
}
