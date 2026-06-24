//! Offline extraction-correctness fixtures.
//!
//! Inspired by obscura-benchmark's `obstacle-course/`: each fixture is a known chunk of HTML
//! with a known-correct extraction result, asserted with no network or browser involved.
//! These lock in the DOM/selector primitives that `kloakt extract` and `--schema` rely on.

use obscura_dom::tree_sink::parse_html;

#[test]
fn extracts_article_title_and_paragraphs() {
    let html = r#"
        <html><body>
          <nav>Home About Contact</nav>
          <article>
            <h1>The Real Title</h1>
            <p>First paragraph.</p>
            <p>Second paragraph with <a href="https://example.com">a link</a>.</p>
          </article>
          <footer>© 2026</footer>
        </body></html>
    "#;
    let dom = parse_html(html);

    let h1 = dom
        .query_selector("article h1")
        .unwrap()
        .expect("article h1 should exist (descendant combinator)");
    assert_eq!(dom.text_content(h1).trim(), "The Real Title");

    let ps = dom.query_selector_all("article p").unwrap();
    assert_eq!(ps.len(), 2, "should find exactly the two article paragraphs");
    assert_eq!(dom.text_content(ps[0]).trim(), "First paragraph.");
    assert!(dom.text_content(ps[1]).contains("a link"));
}

#[test]
fn extracts_item_list_fields() {
    // Mirrors the `--schema` use case: a list of items with name/price/link.
    let html = r#"
      <ul id="products">
        <li class="item"><span class="name">Apple</span><span class="price">$1.20</span><a class="buy" href="/p/apple">Buy</a></li>
        <li class="item"><span class="name">Pear</span><span class="price">$2.50</span><a class="buy" href="/p/pear">Buy</a></li>
        <li class="item"><span class="name">Plum</span><span class="price">$3.00</span><a class="buy" href="/p/plum">Buy</a></li>
      </ul>
    "#;
    let dom = parse_html(html);

    let names: Vec<String> = dom
        .query_selector_all(".item .name")
        .unwrap()
        .iter()
        .map(|&id| dom.text_content(id).trim().to_string())
        .collect();
    assert_eq!(names, vec!["Apple", "Pear", "Plum"]);

    let prices: Vec<String> = dom
        .query_selector_all(".item .price")
        .unwrap()
        .iter()
        .map(|&id| dom.text_content(id).trim().to_string())
        .collect();
    assert_eq!(prices, vec!["$1.20", "$2.50", "$3.00"]);

    let hrefs: Vec<String> = dom
        .query_selector_all("a.buy")
        .unwrap()
        .iter()
        .filter_map(|&id| dom.get_node(id))
        .filter_map(|n| n.get_attribute("href").map(String::from))
        .collect();
    assert_eq!(hrefs, vec!["/p/apple", "/p/pear", "/p/plum"]);
}

#[test]
fn decodes_html_entities() {
    let html = r#"<p id="t">Fish &amp; Chips &lt;tasty&gt; &quot;yum&quot;</p>"#;
    let dom = parse_html(html);
    let p = dom.query_selector("#t").unwrap().unwrap();
    assert_eq!(dom.text_content(p), "Fish & Chips <tasty> \"yum\"");
}

#[test]
fn handles_malformed_html_without_crashing() {
    // Unclosed tags, mismatched nesting — must parse and still expose the text.
    let html = "<div><p>unclosed <b>bold <i>italic</div> trailing text";
    let dom = parse_html(html);
    let all_text = dom.text_content(dom.document());
    assert!(all_text.contains("unclosed"));
    assert!(all_text.contains("italic"));
    assert!(all_text.contains("trailing text"));
}

#[test]
fn id_and_attribute_selectors() {
    let html = r#"<div><input id="email" type="email" name="user_email" placeholder="you@x.com"></div>"#;
    let dom = parse_html(html);
    let input = dom.query_selector("#email").unwrap().unwrap();
    let node = dom.get_node(input).unwrap();
    assert_eq!(node.get_attribute("type"), Some("email"));
    assert_eq!(node.get_attribute("name"), Some("user_email"));
    // attribute selector
    assert!(dom.query_selector(r#"input[type="email"]"#).unwrap().is_some());
}
