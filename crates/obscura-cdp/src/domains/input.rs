use serde_json::{json, Value};

use crate::dispatch::CdpContext;

/// Render `s` as a complete JavaScript string literal, quotes included.
///
/// Every call site here used to hand-roll this with a chain of `.replace()`, and the chain was in
/// the WRONG ORDER: `text.replace('\'', "\\'").replace('\\', "\\\\")` escapes the quote first and
/// then doubles the backslash it just inserted. Typing `O'Brien` emitted
/// `... + 'O\\'Brien'` — the literal ends at `\\'`, so the statement is a syntax error and the
/// keystroke silently does nothing. Worse, a `'` in agent-supplied text closes the string, which
/// is arbitrary JS execution in the page for a tool whose entire job is visiting untrusted pages
/// and typing what it finds there.
///
/// serde_json produces a correctly escaped JSON string, and every JSON string is a valid JS string
/// literal — so this delegates rather than hand-rolling it again. U+2028/U+2029 are legal raw in
/// JSON but were illegal raw in JS string literals before ES2019, so they are escaped too.
fn js_literal(s: &str) -> String {
    let out = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    if out.contains('\u{2028}') || out.contains('\u{2029}') {
        return out.replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
    }
    out
}

/// CDP button name -> (MouseEvent.button, MouseEvent.buttons bitmask while held).
///
/// Both values were PARSED and then thrown away: every dispatched event hardcoded `button:0`, so a
/// right-click arrived at the page as a left-click and no `contextmenu` ever fired. An agent
/// asking for a context menu got the primary action instead — silently, and with no way to tell.
fn dom_button(name: &str) -> (u8, u8) {
    match name {
        "middle" => (1, 4),
        "right" => (2, 2),
        "back" => (3, 8),
        "forward" => (4, 16),
        _ => (0, 1), // "left", "none", and anything unrecognised
    }
}

pub async fn handle(
    method: &str,
    params: &Value,
    ctx: &mut CdpContext,
    session_id: &Option<String>,
) -> Result<Value, String> {
    match method {
        "dispatchMouseEvent" => {
            let event_type = params.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let x = params.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let y = params.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let button = params.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            let click_count = params.get("clickCount").and_then(|v| v.as_u64()).unwrap_or(1);

            let (btn, buttons) = dom_button(button);
            // clickCount was parsed and discarded too, so `detail` was always 0 and a double-click
            // arrived as a single click — any `dblclick` handler or `detail === 2` check never ran.
            let detail = click_count.min(u32::MAX as u64);

            if event_type == "mousePressed" {
                if let Some(page) = ctx.get_session_page_mut(session_id) {
                    // A real browser fires `contextmenu` for the secondary button and does NOT
                    // fire `click`; only the primary button activates a link.
                    let activation = if btn == 2 {
                        format!(
                            "var menu = new MouseEvent('contextmenu', {{bubbles:true,cancelable:true,clientX:{x},clientY:{y},button:2,buttons:2,detail:{detail}}});\
                             target.dispatchEvent(menu);",
                            x = x, y = y, detail = detail,
                        )
                    } else {
                        let follow = if btn == 0 {
                            "if (!cancelled) {\
                                var link = target.closest ? target.closest('a[href]') : null;\
                                if (!link && target.tagName === 'A' && target.getAttribute('href')) link = target;\
                                if (link) {\
                                    var href = link.getAttribute('href');\
                                    if (href && !href.startsWith('#') && !href.startsWith('javascript:')) {\
                                        location.assign(href);\
                                    }\
                                }\
                            }"
                        } else {
                            ""
                        };
                        let dbl = if btn == 0 && click_count >= 2 {
                            format!(
                                "var dbl = new MouseEvent('dblclick', {{bubbles:true,cancelable:true,clientX:{x},clientY:{y},button:0,buttons:0,detail:{detail}}});\
                                 target.dispatchEvent(dbl);",
                                x = x, y = y, detail = detail,
                            )
                        } else {
                            String::new()
                        };
                        format!(
                            "var click = new MouseEvent('click', {{bubbles:true,cancelable:true,clientX:{x},clientY:{y},button:{btn},buttons:0,detail:{detail}}});\
                             var cancelled = !target.dispatchEvent(click);\
                             {follow}{dbl}",
                            x = x, y = y, btn = btn, detail = detail, follow = follow, dbl = dbl,
                        )
                    };

                    let code = format!(
                        "(function() {{\
                            var target = globalThis.__obscura_click_target || document.activeElement || document.body;\
                            if (!target) return;\
                            var evt = new MouseEvent('mousedown', {{bubbles:true,cancelable:true,clientX:{x},clientY:{y},button:{btn},buttons:{buttons},detail:{detail}}});\
                            target.dispatchEvent(evt);\
                            {activation}\
                        }})()",
                        x = x, y = y, btn = btn, buttons = buttons, detail = detail,
                        activation = activation,
                    );
                    page.evaluate(&code);
                }
            } else if event_type == "mouseReleased" {
                if let Some(page) = ctx.get_session_page_mut(session_id) {
                    let code = format!(
                        "(function() {{\
                            var target = globalThis.__obscura_click_target || document.activeElement || document.body;\
                            if (!target) return;\
                            var evt = new MouseEvent('mouseup', {{bubbles:true,cancelable:true,clientX:{x},clientY:{y},button:{btn},buttons:0,detail:{detail}}});\
                            target.dispatchEvent(evt);\
                        }})()",
                        x = x, y = y, btn = btn, detail = detail,
                    );
                    page.evaluate(&code);
                }
            }

            Ok(json!({}))
        }
        "dispatchKeyEvent" => {
            let event_type = params.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let key = params.get("key").and_then(|v| v.as_str()).unwrap_or("");
            let code = params.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("");

            if let Some(page) = ctx.get_session_page_mut(session_id) {
                match event_type {
                    "keyDown" | "rawKeyDown" => {
                        let js = format!(
                            "(function() {{\
                                var target = document.activeElement || document.body;\
                                var evt = new KeyboardEvent('keydown', {{bubbles:true,cancelable:true,key:{key},code:{code}}});\
                                target.dispatchEvent(evt);\
                            }})()",
                            key = js_literal(key),
                            code = js_literal(code),
                        );
                        page.evaluate(&js);

                        if !text.is_empty() && text != "\r" && text != "\n" {
                            let js = format!(
                                "(function() {{\
                                    var target = document.activeElement;\
                                    if (target && (target.localName === 'input' || target.localName === 'textarea')) {{\
                                        target.value = (target.value || '') + {text};\
                                        target.dispatchEvent(new Event('input', {{bubbles:true}}));\
                                    }}\
                                }})()",
                                text = js_literal(text),
                            );
                            page.evaluate(&js);
                        }

                        if key == "Enter" {
                            let js = "(function() {\
                                var target = document.activeElement;\
                                if (target) {\
                                    target.dispatchEvent(new KeyboardEvent('keypress', {bubbles:true,key:'Enter',code:'Enter'}));\
                                    var form = target.form || target.closest && target.closest('form');\
                                    if (form && typeof form.submit === 'function') form.submit();\
                                }\
                            })()";
                            page.evaluate(js);
                        }

                        if key == "Backspace" {
                            let js = "(function() {\
                                var target = document.activeElement;\
                                if (target && (target.localName === 'input' || target.localName === 'textarea')) {\
                                    target.value = target.value.slice(0, -1);\
                                    target.dispatchEvent(new Event('input', {bubbles:true}));\
                                }\
                            })()";
                            page.evaluate(js);
                        }
                    }
                    "keyUp" => {
                        let js = format!(
                            "(function() {{\
                                var target = document.activeElement || document.body;\
                                var evt = new KeyboardEvent('keyup', {{bubbles:true,key:{key},code:{code}}});\
                                target.dispatchEvent(evt);\
                            }})()",
                            key = js_literal(key),
                            code = js_literal(code),
                        );
                        page.evaluate(&js);
                    }
                    "char" => {
                        if !text.is_empty() {
                            let js = format!(
                                "(function() {{\
                                    var target = document.activeElement;\
                                    if (target && (target.localName === 'input' || target.localName === 'textarea')) {{\
                                        target.value = (target.value || '') + {text};\
                                        target.dispatchEvent(new Event('input', {{bubbles:true}}));\
                                    }}\
                                }})()",
                                text = js_literal(text),
                            );
                            page.evaluate(&js);
                        }
                    }
                    _ => {}
                }
            }

            Ok(json!({}))
        }
        "dispatchTouchEvent" => Ok(json!({})),
        "setIgnoreInputEvents" => Ok(json!({})),
        _ => Err(format!("Unknown Input method: {}", method)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- js_literal -----------------------------------------------------------------

    #[test]
    fn apostrophes_do_not_terminate_the_literal() {
        // THE BUG: `text.replace('\'', "\\'").replace('\\', "\\\\")` escaped the quote first and
        // then doubled the backslash it had just inserted, so `O'Brien` became `'O\\'Brien'`.
        // That literal ends at `\\'` — a syntax error, and the keystroke silently did nothing.
        let lit = js_literal("O'Brien");
        assert!(!lit.contains("\\\\'"), "backslash doubled after the quote escape: {}", lit);
        assert_eq!(lit, "\"O'Brien\"");
    }

    #[test]
    fn a_quote_cannot_break_out_and_inject() {
        // The same defect is arbitrary JS execution in the page: a `'` closed the string, and this
        // browser exists to visit untrusted pages and type what an agent read off them.
        let attack = "x'); globalThis.__pwned = 1; ('";
        let lit = js_literal(attack);
        assert!(lit.starts_with('"') && lit.ends_with('"'));
        // exactly two quote characters: the delimiters. Nothing inside can close it.
        assert_eq!(lit.matches('"').count(), 2, "payload escaped its delimiters: {}", lit);
    }

    #[test]
    fn backslashes_are_escaped_exactly_once() {
        assert_eq!(js_literal(r"a\b"), r#""a\\b""#);
        assert_eq!(js_literal(r"C:\Users\x"), r#""C:\\Users\\x""#);
    }

    #[test]
    fn control_characters_and_newlines_survive() {
        // A raw newline inside a JS string literal is also a syntax error. The old replace-chain
        // did not touch them at all.
        assert_eq!(js_literal("a\nb"), r#""a\nb""#);
        assert_eq!(js_literal("a\rb"), r#""a\rb""#);
        assert_eq!(js_literal("a\tb"), r#""a\tb""#);
    }

    #[test]
    fn line_separators_are_escaped() {
        // Legal raw in JSON, illegal raw in a JS string literal before ES2019.
        let lit = js_literal("a\u{2028}b\u{2029}c");
        assert!(!lit.contains('\u{2028}') && !lit.contains('\u{2029}'), "{}", lit);
        assert!(lit.contains("\\u2028") && lit.contains("\\u2029"));
    }

    // ---- dom_button -----------------------------------------------------------------

    #[test]
    fn every_cdp_button_maps_to_its_dom_code() {
        // THE BUG: `button` was parsed from the CDP params and then every dispatched event
        // hardcoded `button:0`, so a right-click reached the page as a left-click.
        assert_eq!(dom_button("left"), (0, 1));
        assert_eq!(dom_button("middle"), (1, 4));
        assert_eq!(dom_button("right"), (2, 2));
        assert_eq!(dom_button("back"), (3, 8));
        assert_eq!(dom_button("forward"), (4, 16));
    }

    #[test]
    fn an_unknown_button_falls_back_to_primary() {
        // CDP also sends "none"; anything unrecognised must behave, not panic.
        assert_eq!(dom_button("none"), (0, 1));
        assert_eq!(dom_button(""), (0, 1));
        assert_eq!(dom_button("wheel-left"), (0, 1));
    }

    #[test]
    fn the_buttons_bitmask_is_distinct_per_button() {
        // `buttons` is a bitmask of what is HELD; a page reading it must be able to tell them
        // apart, which a hardcoded 0 made impossible.
        let masks: Vec<u8> = ["left", "middle", "right", "back", "forward"]
            .iter()
            .map(|b| dom_button(b).1)
            .collect();
        let mut sorted = masks.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), masks.len(), "two buttons share a bitmask: {:?}", masks);
    }
}
