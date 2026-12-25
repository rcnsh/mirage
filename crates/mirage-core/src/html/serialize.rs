//! `str(tag)`: Beautiful Soup's serializer with the "minimal" formatter.

use super::tree::{AttrValue, Document, NodeData, NodeId, VOID_ELEMENTS};

fn substitute_xml(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

fn quoted_attribute(value: &str, out: &mut String) {
    let quote = if value.contains('"') && !value.contains('\'') { '\'' } else { '"' };
    out.push(quote);
    out.push_str(&if quote == '"' { value.replace('"', "&quot;") } else { value.to_owned() });
    out.push(quote);
}

/// `ContentMetaAttributeValue.substitute_encoding("utf-8")`: the `charset=` part becomes utf-8.
fn content_charset(original: &str) -> String {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"(?m)((^|;)\s*charset=)([^;]*)").expect("valid regex"));
    RE.replace_all(original, "${1}utf-8").into_owned()
}

impl Document {
    /// The node and everything under it as HTML, as `str(node)` gives it.
    pub(crate) fn serialize(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.write(id, &mut out);
        out
    }

    fn write(&self, id: NodeId, out: &mut String) {
        match self.data(id) {
            NodeData::Document => {
                for &c in self.children(id) {
                    self.write(c, out);
                }
            }
            NodeData::Element(e) => {
                out.push('<');
                out.push_str(&e.name);
                let mut attrs: Vec<&(String, AttrValue)> = e.attrs.iter().collect();
                attrs.sort_by(|a, b| a.0.cmp(&b.0));
                for (k, v) in attrs {
                    out.push(' ');
                    out.push_str(k);
                    out.push('=');
                    let value = match v {
                        AttrValue::Charset(_) => "utf-8".to_string(),
                        AttrValue::ContentCharset(s) => content_charset(s),
                        other => other.as_text(),
                    };
                    let mut escaped = String::with_capacity(value.len());
                    substitute_xml(&value, &mut escaped);
                    quoted_attribute(&escaped, out);
                }
                let children = self.children(id);
                if children.is_empty() && VOID_ELEMENTS.contains(&e.name.as_str()) {
                    out.push_str("/>");
                    return;
                }
                out.push('>');
                for &c in children {
                    self.write(c, out);
                }
                out.push_str("</");
                out.push_str(&e.name);
                out.push('>');
            }
            NodeData::Text(s) => {
                let raw = self.parent(id).and_then(|p| self.element(p)).is_some_and(|p| p.name == "script" || p.name == "style");
                if raw {
                    out.push_str(s);
                } else {
                    substitute_xml(s, out);
                }
            }
            NodeData::Comment(s) => {
                out.push_str("<!--");
                out.push_str(s);
                out.push_str("-->");
            }
            NodeData::Doctype(s) => {
                out.push_str("<!DOCTYPE ");
                out.push_str(s);
                out.push_str(">\n");
            }
            NodeData::CData(s) => {
                out.push_str("<![CDATA[");
                out.push_str(s);
                out.push_str("]]>");
            }
            NodeData::Pi(s) => {
                out.push_str("<?");
                out.push_str(s);
                out.push('>');
            }
            NodeData::Declaration(s) => {
                out.push_str("<?");
                out.push_str(s);
                out.push_str("?>");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::html::parse;
    use crate::html::tree::ROOT;

    fn roundtrip(html: &str) -> String {
        let doc = parse(html);
        doc.serialize(ROOT)
    }

    #[test]
    fn matches_beautiful_soup() {
        // Each expected string is what `str(BeautifulSoup(html, "html.parser"))` printed.
        assert_eq!(
            roundtrip(r#"<meta charset="UTF-8"><META http-equiv="Content-Type" content="text/html; charset=ISO-8859-1">"#),
            r#"<meta charset="utf-8"/><meta content="text/html; charset=utf-8" http-equiv="Content-Type"/>"#
        );
        assert_eq!(
            roundtrip(
                r#"<!DOCTYPE html><html><p class="a  b" id=x data-q='say "hi"' title="it&#39;s &quot;x&quot;">a&amp;b &lt; c &gt; d &nbsp; &copy &foo; &#150; &#x27;</p><br><br/></br><input disabled><div/><script>if (a<b && c) {}</script><style>a>b{}</style><textarea>  x &amp; </textarea><title>T &amp; t</title></html>"#
            ),
            "<!DOCTYPE html>\n<html><p class=\"a b\" data-q='say \"hi\"' id=\"x\" title=\"it's &quot;x&quot;\">a&amp;b &lt; c &gt; d \u{a0} © &amp;foo – '</p><br/><br/><input disabled=\"\"/><div></div><script>if (a<b && c) {}</script><style>a>b{}</style><textarea>  x &amp; </textarea><title>T &amp; t</title></html>"
        );
        assert_eq!(
            roundtrip("<?xml version=\"1.0\"?><!-- c --><![CDATA[x<y]]><p>   </p><pre>  \n </pre>\n\n<p>\t</p><svg viewBox=\"0 0 1 1\"><path d=\"M0\"/></svg>"),
            "<?xml version=\"1.0\"?><!-- c --><![CDATA[x<y]]><p> </p><pre>  \n </pre>\n<p> </p><svg viewbox=\"0 0 1 1\"><path d=\"M0\"></path></svg>"
        );
        for (html, expected) in [
            ("<p>&#65ab c\nmore</p>", "<p>Aab c</p>"),
            ("&#12ab", "\u{c}ab"),
            ("<p>a &#x41G b</p>", "<p>a AG b</p>"),
            ("<p>&#x4aFg", "<p>үg</p>"),
            ("<p>&#xzz; &# x</p>", "<p>&amp;#xzz; &amp;# x</p>"),
            ("&#0;&#128;&#x110000;&#xD800;", "\u{fffd}€\u{fffd}\u{fffd}"),
            ("<a b='>x</a>", ""),
            ("<a b= '>x</a>", "<a '=\"\" b=\"\">x</a>"),
            ("<a b= \"c d>x</a>", "<a \"c=\"\" b=\"\" d=\"\">x</a>"),
            (r##"<a t="&#38=1&amp=2&amp;=3&copy=4&copy5&#x26;&# &;">x</a>"##, r##"<a t="&amp;=1&amp;amp=2&amp;=3&amp;copy=4&amp;copy5&amp;&amp;# &amp;;">x</a>"##),
            ("<!-->x-->y<!--->z<!--a--!>w", "<!-- -->x--&gt;y<!-- -->z<!--a-->w"),
        ] {
            assert_eq!(roundtrip(html), expected, "{html}");
        }
    }
}
