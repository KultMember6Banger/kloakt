use crate::tree::{DomTree, NodeData, NodeId};

impl DomTree {
    pub fn outer_html(&self, node_id: NodeId) -> String {
        let mut buf = String::new();
        self.serialize_node(node_id, true, &mut buf);
        buf
    }

    pub fn inner_html(&self, node_id: NodeId) -> String {
        let mut buf = String::new();
        self.serialize_children(node_id, &mut buf);
        buf
    }

    fn serialize_node(&self, node_id: NodeId, include_self: bool, buf: &mut String) {
        self.serialize_walk(vec![Frame::Open { id: node_id, include_self }], buf);
    }

    fn serialize_children(&self, node_id: NodeId, buf: &mut String) {
        // Seed the work-stack with the node's children, in reverse so they pop in
        // document order.
        let stack: Vec<Frame> = self
            .children(node_id)
            .into_iter()
            .rev()
            .map(|id| Frame::Open { id, include_self: true })
            .collect();
        self.serialize_walk(stack, buf);
    }

    /// Iterative serialization driver. Uses an explicit heap stack instead of
    /// recursion so deeply-nested markup cannot overflow the call stack.
    fn serialize_walk(&self, mut stack: Vec<Frame>, buf: &mut String) {
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Close(tag) => {
                    buf.push_str("</");
                    buf.push_str(&tag);
                    buf.push('>');
                }
                Frame::Open { id, include_self } => {
                    let node = match self.get_node(id) {
                        Some(n) => n,
                        None => continue,
                    };
                    match &node.data {
                        NodeData::Document => {
                            for child in self.children(id).into_iter().rev() {
                                stack.push(Frame::Open { id: child, include_self: true });
                            }
                        }
                        NodeData::Doctype { name, .. } => {
                            buf.push_str("<!DOCTYPE ");
                            buf.push_str(name);
                            buf.push('>');
                        }
                        NodeData::Element { name, attrs, .. } => {
                            let tag = name.local.as_ref();
                            if include_self {
                                buf.push('<');
                                buf.push_str(tag);
                                for attr in attrs {
                                    buf.push(' ');
                                    buf.push_str(attr.name.local.as_ref());
                                    buf.push_str("=\"");
                                    escape_attr(&attr.value, buf);
                                    buf.push('"');
                                }
                                buf.push('>');
                            }

                            if !is_void_element(tag) {
                                // Push the close tag first so it's emitted after all
                                // children (which are pushed on top, in document order).
                                if include_self {
                                    stack.push(Frame::Close(tag.to_string()));
                                }
                                for child in self.children(id).into_iter().rev() {
                                    stack.push(Frame::Open { id: child, include_self: true });
                                }
                            }
                        }
                        NodeData::Text { contents } => {
                            let parent_is_raw = node
                                .parent
                                .and_then(|pid| {
                                    self.with_node(pid, |p| {
                                        p.as_element()
                                            .map(|name| is_raw_text_element(name.local.as_ref()))
                                            .unwrap_or(false)
                                    })
                                })
                                .unwrap_or(false);

                            if parent_is_raw {
                                buf.push_str(contents);
                            } else {
                                escape_text(contents, buf);
                            }
                        }
                        NodeData::Comment { contents } => {
                            buf.push_str("<!--");
                            buf.push_str(contents);
                            buf.push_str("-->");
                        }
                        NodeData::ProcessingInstruction { target, data } => {
                            buf.push_str("<?");
                            buf.push_str(target);
                            buf.push(' ');
                            buf.push_str(data);
                            buf.push('>');
                        }
                    }
                }
            }
        }
    }
}

/// A unit of serialization work for the iterative driver.
enum Frame {
    /// Serialize this node (and schedule its children + close tag).
    Open { id: NodeId, include_self: bool },
    /// Emit a closing tag, after the node's children have been serialized.
    Close(String),
}

fn escape_text(s: &str, buf: &mut String) {
    for c in s.chars() {
        match c {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            _ => buf.push(c),
        }
    }
}

fn escape_attr(s: &str, buf: &mut String) {
    for c in s.chars() {
        match c {
            '&' => buf.push_str("&amp;"),
            '"' => buf.push_str("&quot;"),
            _ => buf.push(c),
        }
    }
}

fn is_void_element(tag: &str) -> bool {
    matches!(
        tag,
        "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta"
            | "param" | "source" | "track" | "wbr"
    )
}

fn is_raw_text_element(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "textarea" | "title")
}

#[cfg(test)]
mod tests {
    use crate::tree_sink::parse_html;

    #[test]
    fn test_outer_html() {
        let tree = parse_html(r#"<div id="test"><p>Hello</p></div>"#);
        let div = tree.get_element_by_id("test").unwrap();
        let html = tree.outer_html(div);
        assert!(html.contains(r#"<div id="test">"#));
        assert!(html.contains("<p>Hello</p>"));
        assert!(html.contains("</div>"));
    }

    #[test]
    fn test_inner_html() {
        let tree = parse_html(r#"<div id="test"><p>Hello</p><p>World</p></div>"#);
        let div = tree.get_element_by_id("test").unwrap();
        let html = tree.inner_html(div);
        assert!(html.contains("<p>Hello</p>"));
        assert!(html.contains("<p>World</p>"));
        assert!(!html.contains("<div"));
    }

    #[test]
    fn test_serialize_attributes() {
        let tree = parse_html(r#"<a href="https://example.com" class="link">Click</a>"#);
        let a = tree.query_selector("a").unwrap().unwrap();
        let html = tree.outer_html(a);
        assert!(html.contains("href=\"https://example.com\""));
        assert!(html.contains("class=\"link\""));
    }

    #[test]
    fn test_serialize_special_chars() {
        let tree = parse_html("<p>Hello &amp; World &lt;3</p>");
        let p = tree.query_selector("p").unwrap().unwrap();
        let html = tree.outer_html(p);
        assert!(html.contains("&amp;"));
        assert!(html.contains("&lt;"));
    }

    #[test]
    fn test_void_elements() {
        let tree = parse_html(r#"<img src="test.png"><br>"#);
        let img = tree.query_selector("img").unwrap().unwrap();
        let html = tree.outer_html(img);
        assert!(html.contains("<img"));
        assert!(!html.contains("</img>"));
    }

    #[test]
    fn test_deeply_nested_does_not_overflow() {
        // Regression: serialize/text_content/import used to recurse one frame per nesting
        // level and overflowed the stack on adversarial markup. With ~20k levels the old
        // recursive code aborted; the iterative versions must handle it without panicking.
        const DEPTH: usize = 12_000;
        let html = format!("{}deep{}", "<div>".repeat(DEPTH), "</div>".repeat(DEPTH));
        let tree = parse_html(&html);
        let doc = tree.document();

        // text_content (iterative collect) — must find the innermost text.
        assert!(tree.text_content(doc).contains("deep"));
        // outer_html (iterative serialize) — must round-trip without overflow.
        assert!(tree.outer_html(doc).contains("deep"));
    }
}
