//! Bounded, namespace-independent XML tree shared by decrypted QRC and TTML.
use quick_xml::{events::Event, Reader};
use std::collections::HashMap;

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub name: String,
    pub attrs: HashMap<String, String>,
    pub children: Vec<Node>,
    pub text: String,
}
impl Node {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str)
    }
    pub fn content(&self) -> String {
        if self.name == "br" {
            return "\n".into();
        }
        if self.name == "#text" {
            return self.text.clone();
        }
        self.children.iter().map(Self::content).collect()
    }
    pub fn visit<'a>(&'a self, name: &str, out: &mut Vec<&'a Node>) {
        if self.name == name {
            out.push(self);
        }
        for child in &self.children {
            child.visit(name, out);
        }
    }
}
pub fn parse(text: &str) -> Result<Node, String> {
    if text.len() > 4 * 1024 * 1024 {
        return Err("歌词文件超过 4 MB".into());
    }
    let mut reader = Reader::from_str(text.trim_start_matches('\u{feff}'));
    let mut stack = vec![Node::default()];
    let mut count = 0;
    let mut events = 0;
    loop {
        events += 1;
        if events > 200_000 {
            return Err("歌词 XML 内容节点过多".into());
        }
        match reader
            .read_event()
            .map_err(|e| format!("歌词 XML 损坏：{e}"))?
        {
            Event::Start(tag) => {
                let node = element(&tag, &reader)?;
                count += 1;
                if count > 100_000 || stack.len() > 64 {
                    return Err("歌词 XML 结构过大".into());
                }
                stack.push(node);
            }
            Event::Empty(tag) => {
                count += 1;
                if count > 100_000 {
                    return Err("歌词 XML 结构过大".into());
                }
                let node = element(&tag, &reader)?;
                stack.last_mut().unwrap().children.push(node);
            }
            Event::End(_) => {
                if stack.len() < 2 {
                    return Err("歌词 XML 标签不配对".into());
                }
                let node = stack.pop().unwrap();
                stack.last_mut().unwrap().children.push(node);
            }
            Event::Text(text) => {
                let decoded = text.decode().map_err(|e| e.to_string())?;
                let value = quick_xml::escape::unescape(&decoded)
                    .map_err(|e| e.to_string())?
                    .into_owned();
                stack.last_mut().unwrap().children.push(Node {
                    name: "#text".into(),
                    text: value,
                    ..Node::default()
                });
            }
            Event::CData(text) => {
                stack.last_mut().unwrap().children.push(Node {
                    name: "#text".into(),
                    text: text.decode().map_err(|e| e.to_string())?.into_owned(),
                    ..Node::default()
                });
            }
            Event::GeneralRef(reference) => {
                let name = reference.decode().map_err(|e| e.to_string())?;
                let value = quick_xml::escape::unescape(&format!("&{name};"))
                    .map_err(|e| e.to_string())?
                    .into_owned();
                stack.last_mut().unwrap().children.push(Node {
                    name: "#text".into(),
                    text: value,
                    ..Node::default()
                });
            }
            Event::DocType(_) => return Err("歌词 XML 不支持 DTD".into()),
            Event::Eof => break,
            _ => {}
        }
    }
    if stack.len() != 1 {
        return Err("歌词 XML 未完整结束".into());
    }
    Ok(stack.pop().unwrap())
}
fn element(
    tag: &quick_xml::events::BytesStart<'_>,
    reader: &Reader<&[u8]>,
) -> Result<Node, String> {
    let name = String::from_utf8_lossy(tag.local_name().as_ref()).into_owned();
    let mut node = Node {
        name,
        ..Node::default()
    };
    for attr in tag.attributes() {
        let attr = attr.map_err(|e| e.to_string())?;
        let key = String::from_utf8_lossy(attr.key.local_name().as_ref()).into_owned();
        let value = attr
            .decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, reader.decoder())
            .map_err(|e| e.to_string())?
            .into_owned();
        node.attrs.insert(key, value);
    }
    Ok(node)
}
