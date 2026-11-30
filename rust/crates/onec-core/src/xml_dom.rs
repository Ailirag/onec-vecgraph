//! Lightweight flat-arena XML tree built on top of `quick-xml::NsReader`.
//!
//! Tracks namespaces, attributes, text content, and raw byte ranges (for faithful
//! `_flatten_properties` inner-XML capture without re-serializing).

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use quick_xml::NsReader;
use std::path::Path;

pub const NS_NONE: u8 = 0;
pub const NS_MD: u8 = 1;
pub const NS_V8: u8 = 2;
pub const NS_XR: u8 = 3;
pub const NS_CFG: u8 = 4;
pub const NS_ROLES: u8 = 5;
pub const NS_PREDEF: u8 = 6;
pub const NS_DUMPINFO: u8 = 7;
pub const NS_LOGFORM: u8 = 8;
pub const NS_OTHER: u8 = 9;

pub const URI_MD: &[u8] = b"http://v8.1c.ru/8.3/MDClasses";
pub const URI_V8: &[u8] = b"http://v8.1c.ru/8.1/data/core";
pub const URI_XR: &[u8] = b"http://v8.1c.ru/8.3/xcf/readable";
pub const URI_CFG: &[u8] = b"http://v8.1c.ru/8.1/data/enterprise/current-config";
pub const URI_ROLES: &[u8] = b"http://v8.1c.ru/8.2/roles";
pub const URI_PREDEF: &[u8] = b"http://v8.1c.ru/8.3/xcf/predef";
pub const URI_DUMPINFO: &[u8] = b"http://v8.1c.ru/8.3/xcf/dumpinfo";
pub const URI_LOGFORM: &[u8] = b"http://v8.1c.ru/8.3/xcf/logform";

#[inline]
fn classify_ns(res: ResolveResult<'_>) -> u8 {
    match res {
        ResolveResult::Unbound => NS_NONE,
        ResolveResult::Bound(ns) => match ns.as_ref() {
            URI_MD => NS_MD,
            URI_V8 => NS_V8,
            URI_XR => NS_XR,
            URI_CFG => NS_CFG,
            URI_ROLES => NS_ROLES,
            URI_PREDEF => NS_PREDEF,
            URI_DUMPINFO => NS_DUMPINFO,
            URI_LOGFORM => NS_LOGFORM,
            _ => NS_OTHER,
        },
        ResolveResult::Unknown(_) => NS_OTHER,
    }
}

#[derive(Debug, Clone)]
pub struct XmlNode {
    pub ns: u8,
    pub local: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// Byte span in original source string of this element's inner content (between `>` and `</tag>`).
    pub inner_start: usize,
    pub inner_end: usize,
    /// For `<v8:Type>` / `<v8:TypeSet>` elements: whether the text QName prefix resolved to `URI_CFG`.
    pub text_prefix_is_cfg: bool,
}

#[derive(Debug)]
pub struct XmlDoc {
    pub src: String,
    pub nodes: Vec<XmlNode>,
    pub root: Option<usize>,
}

impl XmlDoc {
    pub fn parse(src: String) -> Result<Self, String> {
        let mut reader = NsReader::from_str(&src);
        reader.config_mut().trim_text(false);
        reader.config_mut().check_end_names = false;

        let mut nodes: Vec<XmlNode> = Vec::with_capacity(128);
        let mut stack: Vec<usize> = Vec::with_capacity(16);
        let mut root: Option<usize> = None;
        // Track prefixes bound to URI_CFG on the active ancestor chain (stack of (depth, prefix)).
        let mut cfg_prefixes: Vec<(usize, String)> = Vec::new();

        enum Step {
            Start(u8, String, Vec<(String, String)>, Vec<String>),
            Empty(u8, String, Vec<(String, String)>),
            End,
            Text(String),
            CData(String),
            Eof,
            Other,
        }

        loop {
            let event_start_pos = reader.buffer_position() as usize;
            let step = {
                let (ns_res, ev) = reader
                    .read_resolved_event()
                    .map_err(|e| format!("XML error at {}: {}", event_start_pos, e))?;
                let ns = classify_ns(ns_res);
                match ev {
                    Event::Start(e) => {
                        let (attrs, local_cfg) = extract_attrs(&e);
                        let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                        Step::Start(ns, local, attrs, local_cfg)
                    }
                    Event::Empty(e) => {
                        let (attrs, _) = extract_attrs(&e);
                        let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                        Step::Empty(ns, local, attrs)
                    }
                    Event::End(_) => Step::End,
                    Event::Text(e) => match e.unescape() {
                        Ok(u) => Step::Text(u.into_owned()),
                        Err(_) => Step::Other,
                    },
                    Event::CData(e) => {
                        Step::CData(String::from_utf8_lossy(e.as_ref()).into_owned())
                    }
                    Event::Eof => Step::Eof,
                    _ => Step::Other,
                }
            };
            let after_pos = reader.buffer_position() as usize;

            match step {
                Step::Start(ns, local, attrs, local_cfg) => {
                    let depth = stack.len();
                    for p in local_cfg {
                        cfg_prefixes.push((depth, p));
                    }
                    let parent = stack.last().copied();
                    let idx = nodes.len();
                    nodes.push(XmlNode {
                        ns,
                        local,
                        attrs,
                        text: String::new(),
                        parent,
                        children: Vec::new(),
                        inner_start: after_pos,
                        inner_end: after_pos,
                        text_prefix_is_cfg: false,
                    });
                    if let Some(p) = parent {
                        nodes[p].children.push(idx);
                    } else if root.is_none() {
                        root = Some(idx);
                    }
                    stack.push(idx);
                }
                Step::Empty(ns, local, attrs) => {
                    let parent = stack.last().copied();
                    let idx = nodes.len();
                    nodes.push(XmlNode {
                        ns,
                        local,
                        attrs,
                        text: String::new(),
                        parent,
                        children: Vec::new(),
                        inner_start: after_pos,
                        inner_end: after_pos,
                        text_prefix_is_cfg: false,
                    });
                    if let Some(p) = parent {
                        nodes[p].children.push(idx);
                    } else if root.is_none() {
                        root = Some(idx);
                    }
                }
                Step::End => {
                    if let Some(idx) = stack.pop() {
                        let depth = stack.len();
                        nodes[idx].inner_end = event_start_pos;
                        if nodes[idx].ns == NS_V8
                            && (nodes[idx].local == "Type" || nodes[idx].local == "TypeSet")
                        {
                            let trimmed = nodes[idx].text.trim();
                            if let Some((prefix, _)) = trimmed.split_once(':') {
                                nodes[idx].text_prefix_is_cfg =
                                    cfg_prefixes.iter().any(|(_, p)| p == prefix);
                            }
                        }
                        while cfg_prefixes.last().is_some_and(|(d, _)| *d >= depth) {
                            cfg_prefixes.pop();
                        }
                    }
                }
                Step::Text(t) | Step::CData(t) => {
                    if let Some(&idx) = stack.last() {
                        nodes[idx].text.push_str(&t);
                    }
                }
                Step::Eof => break,
                Step::Other => {}
            }
        }

        Ok(Self { src, nodes, root })
    }

    pub fn parse_file(path: &Path) -> Result<Self, String> {
        // XML 1.0 §2.11 requires normalizing CRLF/CR to LF before parsing.
        let src =
            read_text_universal(path).map_err(|e| format!("IO error {}: {}", path.display(), e))?;
        Self::parse(src)
    }

    #[inline]
    pub fn node(&self, idx: usize) -> &XmlNode {
        &self.nodes[idx]
    }

    pub fn first_child(&self, parent: usize) -> Option<usize> {
        self.nodes[parent].children.first().copied()
    }

    pub fn find_child_ns(&self, parent: usize, ns: u8, local: &str) -> Option<usize> {
        self.nodes[parent]
            .children
            .iter()
            .copied()
            .find(|&c| self.nodes[c].ns == ns && self.nodes[c].local == local)
    }

    pub fn find_children_ns<'a>(
        &'a self,
        parent: usize,
        ns: u8,
        local: &'a str,
    ) -> impl Iterator<Item = usize> + 'a {
        self.nodes[parent]
            .children
            .iter()
            .copied()
            .filter(move |&c| self.nodes[c].ns == ns && self.nodes[c].local == local)
    }

    pub fn find_child_local(&self, parent: usize, local: &str) -> Option<usize> {
        self.nodes[parent]
            .children
            .iter()
            .copied()
            .find(|&c| self.nodes[c].ns == NS_NONE && self.nodes[c].local == local)
    }

    pub fn find_children_local<'a>(
        &'a self,
        parent: usize,
        local: &'a str,
    ) -> impl Iterator<Item = usize> + 'a {
        self.nodes[parent]
            .children
            .iter()
            .copied()
            .filter(move |&c| self.nodes[c].ns == NS_NONE && self.nodes[c].local == local)
    }

    pub fn text_ns(&self, parent: Option<usize>, ns: u8, local: &str) -> String {
        let Some(p) = parent else {
            return String::new();
        };
        self.find_child_ns(p, ns, local)
            .map(|c| self.nodes[c].text.trim().to_string())
            .unwrap_or_default()
    }

    pub fn text_local(&self, parent: Option<usize>, local: &str) -> String {
        let Some(p) = parent else {
            return String::new();
        };
        self.find_child_local(p, local)
            .map(|c| self.nodes[c].text.trim().to_string())
            .unwrap_or_default()
    }

    pub fn attr(&self, idx: usize, name: &str) -> Option<String> {
        self.nodes[idx]
            .attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    pub fn raw_inner(&self, idx: usize) -> &str {
        let n = &self.nodes[idx];
        if n.inner_start <= n.inner_end && n.inner_end <= self.src.len() {
            &self.src[n.inner_start..n.inner_end]
        } else {
            ""
        }
    }
}

fn extract_attrs(e: &BytesStart<'_>) -> (Vec<(String, String)>, Vec<String>) {
    let mut attrs = Vec::new();
    let mut cfg_prefixes = Vec::new();
    for a in e.attributes().flatten() {
        let key_bytes = a.key.as_ref();
        if let Some(prefix_bytes) = key_bytes.strip_prefix(b"xmlns:") {
            if let Ok(val) = a.unescape_value() {
                if val.as_bytes() == URI_CFG {
                    cfg_prefixes.push(String::from_utf8_lossy(prefix_bytes).into_owned());
                }
            }
            continue;
        }
        if key_bytes == b"xmlns" {
            continue;
        }
        // Keep local attribute name (matching lxml `.get("uuid")`, `.get("name")`, `.get("id")`)
        let local_key = match key_bytes.iter().rposition(|&b| b == b':') {
            Some(pos) => &key_bytes[pos + 1..],
            None => key_bytes,
        };
        if let Ok(val) = a.unescape_value() {
            attrs.push((
                String::from_utf8_lossy(local_key).into_owned(),
                val.into_owned(),
            ));
        }
    }
    (attrs, cfg_prefixes)
}

/// Read a UTF-8 file stripping leading UTF-8 BOM (`\u{FEFF}`) with lossy fallback.
pub fn read_utf8_nobom(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    match std::str::from_utf8(slice) {
        Ok(s) => Ok(s.to_string()),
        Err(_) => Ok(String::from_utf8_lossy(slice).into_owned()),
    }
}

/// Read a text file normalizing `\r\n` and `\r` to `\n` and stripping UTF-8 BOM
/// (matches Python's `path.read_text(encoding="utf-8-sig", errors="replace")`).
pub fn read_text_universal(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let raw = match std::str::from_utf8(slice) {
        Ok(s) => std::borrow::Cow::Borrowed(s),
        Err(_) => String::from_utf8_lossy(slice),
    };
    if !raw.as_bytes().contains(&b'\r') {
        return Ok(raw.into_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let b = raw.as_bytes();
    let mut i = 0;
    let mut chunk_start = 0;
    while i < b.len() {
        if b[i] == b'\r' {
            out.push_str(&raw[chunk_start..i]);
            out.push('\n');
            if i + 1 < b.len() && b[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            chunk_start = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&raw[chunk_start..]);
    Ok(out)
}
