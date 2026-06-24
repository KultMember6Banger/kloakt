//! `Session` CDP domain (Kloakt extension).
//!
//! A "session" is a NAMED, long-lived `BrowserContext` that the `kloakt serve`
//! daemon keeps alive across multiple short-lived client websocket connections.
//! Each session owns its own cookie jar and HTTP client, so cookies and auth
//! state persist between reconnects. Pages attached to a session (via
//! `Target.createTarget` with `browserContextName`) share that cookie jar.
//!
//! This domain is not part of upstream Chrome DevTools Protocol; it is a Kloakt
//! addition. Method names mirror the daemon vocabulary (open/close/list).
//!
//! Methods:
//!   - `Session.open  { name }`  -> `{ name, browserContextId }`
//!   - `Session.close { name }`  -> `{ ok: bool }`
//!   - `Session.list  {}`        -> `{ sessions: [name, ...] }`

use serde_json::{json, Value};

use crate::dispatch::CdpContext;

pub async fn handle(method: &str, params: &Value, ctx: &mut CdpContext) -> Result<Value, String> {
    match method {
        // Create (or return the existing) named context. Idempotent: opening an
        // already-open session returns the same browserContextId and leaves its
        // cookies/pages intact.
        "open" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or("name required")?;
            if name.is_empty() {
                return Err("name must not be empty".to_string());
            }
            let context = ctx.get_or_create_named_context(name);
            Ok(json!({
                "name": name,
                "browserContextId": context.id,
            }))
        }
        // Drop a named context: its pages, sessions, and cookies are discarded.
        // `ok` is false if no session with that name was open.
        "close" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or("name required")?;
            let ok = ctx.close_named_context(name);
            Ok(json!({ "ok": ok }))
        }
        // List the names of all currently open sessions.
        "list" => {
            let mut sessions = ctx.list_named_contexts();
            sessions.sort();
            Ok(json!({ "sessions": sessions }))
        }
        _ => Err(format!("Unknown Session method: {}", method)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::CdpContext;

    #[tokio::test]
    async fn open_get_list_close_named_context() {
        let mut ctx = CdpContext::new();

        // Open creates a context and reports its browserContextId.
        let res = handle("open", &json!({ "name": "acme" }), &mut ctx)
            .await
            .expect("open should succeed");
        assert_eq!(res["browserContextId"], "acme");
        assert!(ctx.get_named_context("acme").is_some());

        // Open is idempotent: same name returns the same underlying context.
        let first = ctx.get_named_context("acme").unwrap();
        let _ = handle("open", &json!({ "name": "acme" }), &mut ctx).await;
        let second = ctx.get_named_context("acme").unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &second));

        // A page created in the named context shares its cookie jar.
        let page_id = ctx.create_page_in(first.clone());
        assert_eq!(ctx.get_page(&page_id).unwrap().context.id, "acme");

        // List reports the open session.
        let res = handle("list", &json!({}), &mut ctx).await.unwrap();
        assert_eq!(res["sessions"], json!(["acme"]));

        // Close drops the context and its pages.
        let res = handle("close", &json!({ "name": "acme" }), &mut ctx)
            .await
            .unwrap();
        assert_eq!(res["ok"], true);
        assert!(ctx.get_named_context("acme").is_none());
        assert!(ctx.get_page(&page_id).is_none());

        // Closing again is a no-op reported as ok=false.
        let res = handle("close", &json!({ "name": "acme" }), &mut ctx)
            .await
            .unwrap();
        assert_eq!(res["ok"], false);

        // List is now empty.
        let res = handle("list", &json!({}), &mut ctx).await.unwrap();
        assert_eq!(res["sessions"], json!([]));
    }

    #[tokio::test]
    async fn open_requires_name() {
        let mut ctx = CdpContext::new();
        assert!(handle("open", &json!({}), &mut ctx).await.is_err());
        assert!(handle("open", &json!({ "name": "" }), &mut ctx).await.is_err());
    }
}
