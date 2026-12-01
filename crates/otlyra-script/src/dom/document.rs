//! `Document`, `DocumentFragment` and `DocumentType`.
//!
//! The document is the one node script can always reach and the one that
//! makes the others: every node a page creates is created here, in the lent
//! arena, and is detached until something inserts it.

use html5ever::{LocalName, Namespace, Prefix, QualName, ns};
use otlyra_dom::{DocumentMutator, NodeData};
use otter_macros::js_class;
use otter_runtime::marshal::JsError;

use super::element::{self, is_valid_attribute_name};
use super::identity::JsNode;
use super::node::{
    DocumentFragmentRef, DocumentRef, DocumentTypeRef, NodeRef, illegal_constructor, same_document,
};
use super::tree;
use super::{Navigation, with_document, with_document_mut};

/// Whether `name` may name an element.
///
/// The DOM's "valid element local name" (2025): an ASCII letter first, then
/// anything but ASCII whitespace, NUL, `/` and `>` — or, starting with a
/// non-ASCII character, the XML name characters, which are approximated here
/// by refusing the same few. Narrow enough that `createElement("<div>")` still
/// throws, which is what the check is for.
fn is_valid_element_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == ':' || !first.is_ascii())
        && !name.contains(|letter: char| {
            letter.is_ascii_whitespace() || matches!(letter, '\0' | '/' | '>' | '<')
        })
}

fn invalid_name(name: &str) -> JsError {
    tree::exception(
        "InvalidCharacterError",
        format!("{name:?} is not a valid element name"),
    )
}

// ------------------------------------------------------------ Document

#[js_class(name = "Document", feature = WEB, extends = NodeRef)]
impl DocumentRef {
    #[constructor]
    fn js_new() -> Result<DocumentRef, JsError> {
        Err(illegal_constructor("Document"))
    }

    /// The document of the page this isolate is running.
    ///
    /// Not part of the platform: it is how the glue gets hold of the
    /// singleton, and the glue removes it from the class afterwards.
    #[static_method(name = "__self")]
    fn js_self() -> Result<JsNode, JsError> {
        let owner = super::lent_document().ok_or_else(|| {
            JsError::Type("there is no document for this isolate right now".to_owned())
        })?;
        with_document(owner, |document| JsNode::new(owner, document.root()))
    }

    /// A new, empty document of `content_type`, beside the page's: what
    /// `createHTMLDocument`, `createDocument` and `DOMParser` are made from.
    /// Not part of the platform; the glue takes it.
    #[static_method(name = "__create")]
    fn js_create_document(content_type: String) -> Result<JsNode, JsError> {
        let owner = super::lent_document().ok_or_else(|| {
            JsError::Type("there is no document for this isolate right now".to_owned())
        })?;
        with_document_mut(owner, |document| {
            let created = DocumentMutator::new(document)
                .create_document(otlyra_dom::SecondaryDocument { content_type });
            JsNode::new(owner, created)
        })
    }

    /// The `contentType` of a document script made, or `None` for the page's.
    /// Not part of the platform.
    #[method(name = "__contentType")]
    fn js_secondary_content_type(&self) -> Result<Option<String>, JsError> {
        with_document(self.node.doc, |document| {
            document
                .secondary_document(self.node.id)
                .map(|kind| kind.content_type.clone())
        })
    }

    /// Replace what a document script made holds with what `markup` parses
    /// to, as HTML or as XML by its type. An XML error leaves a
    /// `<parsererror>` as the document's element, as browsers do. Not part
    /// of the platform: `DOMParser` and `document.write` use it.
    #[method(name = "__parse")]
    fn js_parse(&self, markup: String) -> Result<(), JsError> {
        let id = self.node.id;
        with_document_mut(self.node.doc, |document| {
            let Some(kind) = document.secondary_document(id).cloned() else {
                return Err(tree::exception(
                    "InvalidStateError",
                    "only a document script made can be parsed into",
                ));
            };
            DocumentMutator::new(document).remove_children(id);
            if kind.is_html() {
                super::markup::parse_document(document, id, &markup)
            } else {
                super::markup::parse_xml_document(document, id, &markup)
            }
        })?
    }

    /// A doctype belonging to this document. Not part of the platform:
    /// `DOMImplementation.createDocumentType` makes one through it.
    #[method(name = "__createDoctype")]
    fn js_create_doctype(
        &self,
        name: String,
        public_id: String,
        system_id: String,
    ) -> Result<JsNode, JsError> {
        self.create(NodeData::Doctype {
            name: name.as_str().into(),
            public_id: public_id.as_str().into(),
            system_id: system_id.as_str().into(),
        })
    }

    /// The document's own address, for the `location` the glue builds.
    #[static_method(name = "__url")]
    fn js_url() -> String {
        super::document_url()
    }

    /// Ask the browser to send a request for `fetch` or `XMLHttpRequest`.
    /// `headers` is one `name: value` per line, which no header value can
    /// break. Answers the number the response will be delivered under. Not
    /// part of the platform.
    #[static_method(name = "__fetch")]
    fn js_fetch(method: String, url: String, headers: String, body: Option<String>) -> f64 {
        let headers = headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
            .collect();
        super::request_page_fetch(method, url, headers, body.map(String::into_bytes), false) as f64
    }

    /// Ask the browser for a script a `<script>` element inserted by script
    /// names, as a script fetch: its answer is taken like `__fetch`'s. Not
    /// part of the platform.
    #[static_method(name = "__fetchScript")]
    fn js_fetch_script(url: String) -> f64 {
        super::request_page_fetch("GET".to_owned(), url, Vec::new(), None, true) as f64
    }

    /// No `<script>` element is running any more. Not part of the platform.
    #[static_method(name = "__clearCurrentScript")]
    fn js_clear_current_script() {
        super::set_current_script(None);
    }

    /// Take the answer to request `id`: `["ok", status, url, kind, count,
    /// name, value…, encoding, body]`, or `["error", why]`, or nothing
    /// if none has come. For binary bodies each code point carries one byte.
    /// Not part of the platform.
    #[static_method(name = "__fetchTake")]
    fn js_fetch_take(id: f64) -> Option<Vec<String>> {
        let response = super::take_page_response(id as u64)?;
        Some(match response {
            Ok(response) => {
                let mut out = vec![
                    "ok".to_owned(),
                    response.status.to_string(),
                    response.url,
                    response.kind.as_str().to_owned(),
                    response.headers.len().to_string(),
                ];
                for (name, value) in response.headers {
                    out.push(name);
                    out.push(value);
                }
                match String::from_utf8(response.body) {
                    Ok(text) => {
                        out.push("utf8".to_owned());
                        out.push(text);
                    }
                    Err(error) => {
                        out.push("bytes".to_owned());
                        out.push(error.into_bytes().into_iter().map(char::from).collect());
                    }
                }
                out
            }
            Err(why) => vec!["error".to_owned(), why],
        })
    }

    /// Move the document to `href` without loading it: what
    /// `history.pushState` does to the URL. Not part of the platform; the
    /// glue checks the address first.
    #[static_method(name = "__setUrl")]
    fn js_set_url(href: String, kind: u32, delta: f64) {
        let kind = match kind {
            0 => otlyra_html::HistoryMove::Push,
            1 => otlyra_html::HistoryMove::Replace,
            2 => otlyra_html::HistoryMove::Traverse(delta as i32),
            _ => otlyra_html::HistoryMove::Followed,
        };
        super::set_document_url(href, kind);
    }

    /// Start a dedicated worker on the script at `url`, or on `source` when
    /// the page read it from an object URL: its number, or null when the page
    /// may have no more. Not part of the platform: `worker.js` calls these.
    #[static_method(name = "__workerStart")]
    fn js_worker_start(url: String, module: bool, source: Option<String>) -> Option<f64> {
        super::with_state_value(|state| state.workers.start(url, module, source))
            .flatten()
            .map(|id| id as f64)
    }

    #[static_method(name = "__workerPost")]
    fn js_worker_post(id: f64, data: String) {
        super::with_state_mut(|state| state.workers.post(id as u64, data));
    }

    #[static_method(name = "__workerTerminate")]
    fn js_worker_terminate(id: f64) {
        super::with_state_mut(|state| state.workers.terminate(id as u64));
    }

    /// Open a WebSocket (`kind` 0, offering the `\n`-separated `protocols`)
    /// or an event stream (`kind` 1) to `url`: its number, or null when there
    /// is no network to open it on. Not part of the platform: `sockets.js`
    /// calls these.
    #[static_method(name = "__socketOpen")]
    fn js_socket_open(kind: u32, url: String, protocols: String, origin: String) -> Option<f64> {
        let kind = match kind {
            0 => crate::sockets::SocketKind::WebSocket {
                protocols: protocols
                    .split('\n')
                    .filter(|protocol| !protocol.is_empty())
                    .map(str::to_owned)
                    .collect(),
            },
            _ => crate::sockets::SocketKind::EventSource,
        };
        super::with_state_value(|state| state.sockets.open(kind, url, origin))
            .flatten()
            .map(|id| id as f64)
    }

    /// Send text, or bytes written as the code units 0–255.
    #[static_method(name = "__socketSend")]
    fn js_socket_send(id: f64, data: String, binary: bool) {
        let command = if binary {
            crate::sockets::SocketCommand::Binary(data.chars().map(|c| c as u32 as u8).collect())
        } else {
            crate::sockets::SocketCommand::Text(data)
        };
        super::with_state_mut(|state| state.sockets.command(id as u64, command));
    }

    #[static_method(name = "__socketClose")]
    fn js_socket_close(id: f64, code: f64, reason: String) {
        let command = crate::sockets::SocketCommand::Close(code as u16, reason);
        super::with_state_mut(|state| state.sockets.command(id as u64, command));
    }

    /// The next thing a connection reported: `[id, type, …]`, or null.
    #[static_method(name = "__socketNextEvent")]
    fn js_socket_next_event() -> Option<Vec<String>> {
        super::with_state_value(|state| state.sockets.next_event()).flatten()
    }

    /// The next message or error a worker sent: `[id, type, data]`, or null.
    #[static_method(name = "__workerNextEvent")]
    fn js_worker_next_event() -> Option<Vec<String>> {
        super::with_state_value(|state| state.workers.next_event())
            .flatten()
            .map(|(id, kind, data)| vec![id.to_string(), kind.to_owned(), data])
    }

    /// What `navigator.userAgent` says. Not part of the platform.
    #[static_method(name = "__userAgent")]
    fn js_user_agent() -> String {
        crate::USER_AGENT.to_owned()
    }

    /// Whether the media query list `query` matches the window as it is now
    /// (CSSOM View §4.2): the `matches` of a `MediaQueryList`. Not part of
    /// the platform.
    #[static_method(name = "__matchMedia")]
    fn js_match_media(query: String) -> bool {
        super::media_matches(&query)
    }

    /// How many items `localStorage` (0) or `sessionStorage` (1) keeps. Not
    /// part of the platform: the `Storage` glue calls these.
    #[static_method(name = "__storageLength")]
    fn js_storage_length(which: u32) -> f64 {
        let (area, origin) = super::storage_area(which);
        area.length(&origin) as f64
    }

    #[static_method(name = "__storageKey")]
    fn js_storage_key(which: u32, index: u32) -> Option<String> {
        let (area, origin) = super::storage_area(which);
        area.key(&origin, index as usize)
    }

    #[static_method(name = "__storageGet")]
    fn js_storage_get(which: u32, key: String) -> Option<String> {
        let (area, origin) = super::storage_area(which);
        area.get(&origin, &key)
    }

    #[static_method(name = "__storageSet")]
    fn js_storage_set(which: u32, key: String, value: String) -> Result<(), JsError> {
        let (area, origin) = super::storage_area(which);
        let old = area.get(&origin, &key);
        area.set(&origin, &key, &value).map_err(|_| {
            tree::exception(
                "QuotaExceededError",
                format!("setting {key:?} would go over the storage quota"),
            )
        })?;
        if which == 0 && old.as_deref() != Some(value.as_str()) {
            super::record_storage_change(&area, &origin, Some(key), old, Some(value));
        }
        Ok(())
    }

    #[static_method(name = "__storageRemove")]
    fn js_storage_remove(which: u32, key: String) {
        let (area, origin) = super::storage_area(which);
        let old = area.get(&origin, &key);
        area.remove(&origin, &key);
        if which == 0 && old.is_some() {
            super::record_storage_change(&area, &origin, Some(key), old, None);
        }
    }

    #[static_method(name = "__storageClear")]
    fn js_storage_clear(which: u32) {
        let (area, origin) = super::storage_area(which);
        let had = area.length(&origin) > 0;
        area.clear(&origin);
        if which == 0 && had {
            super::record_storage_change(&area, &origin, None, None, None);
        }
    }

    /// The next `storage` event: whether the key, old and new values are
    /// present and what they are, then the changing document's address.
    #[static_method(name = "__storageNextEvent")]
    fn js_storage_next_event() -> Option<Vec<String>> {
        super::with_state_value(|state| state.next_storage_event()).flatten()
    }

    // These are taken by the bootstrap, not exposed to the page. A revision
    // is passed as a decimal string so it does not round through a JS number.
    #[static_method(name = "__indexedDbRead")]
    fn js_indexed_db_read(name: String) -> String {
        super::with_state(|state| {
            let Some(access) = &state.indexed_db else {
                return "null".to_owned();
            };
            let (revision, value) = access.store.read(&access.origin, &name);
            let payload = value
                .as_deref()
                .map_or_else(|| "null".to_owned(), crate::page::js_string);
            format!(r#"{{"revision":"{revision}","value":{payload}}}"#)
        })
    }

    #[static_method(name = "__indexedDbCompareAndSwap")]
    fn js_indexed_db_compare_and_swap(
        name: String,
        revision: String,
        value: Option<String>,
    ) -> String {
        use crate::indexeddb_store::IndexedDbError;
        super::with_state(|state| {
            let (Some(access), Ok(revision)) = (&state.indexed_db, revision.parse()) else {
                return "unavailable".to_owned();
            };
            match access
                .store
                .compare_and_swap(&access.origin, &name, revision, value)
            {
                Ok(true) => "ok",
                Ok(false) => "conflict",
                Err(IndexedDbError::QuotaExceeded) => "quota",
                Err(IndexedDbError::InvalidOrigin | IndexedDbError::RevisionExhausted) => {
                    "unavailable"
                }
            }
            .to_owned()
        })
    }

    #[static_method(name = "__indexedDbNames")]
    fn js_indexed_db_names() -> String {
        super::with_state(|state| {
            let Some(access) = &state.indexed_db else {
                return "null".to_owned();
            };
            let names = access
                .store
                .names(&access.origin)
                .iter()
                .map(|name| crate::page::js_string(name))
                .collect::<Vec<_>>()
                .join(",");
            format!("[{names}]")
        })
    }

    /// How many nodes the document has made, for the custom element
    /// checkpoint's "anything new?" — see `custom_elements.js`.
    #[static_method(name = "__nodeCount")]
    fn js_node_count() -> f64 {
        super::node_count() as f64
    }

    /// The page defined a custom element; elements the parser makes from now
    /// on are upgraded before script next runs.
    #[static_method(name = "__customElementsDefined")]
    fn js_custom_elements_defined() {
        super::note_custom_elements();
    }

    /// Whether `name` is a valid custom element name (HTML §4.13.2).
    #[static_method(name = "__isCustomElementName")]
    fn js_is_custom_element_name(name: String) -> bool {
        super::interfaces::is_valid_custom_element_name(&name)
    }

    #[static_method(name = "__timeMetric")]
    fn js_time_metric(which: u32) -> f64 {
        super::time_metric(which)
    }

    #[static_method(name = "__windowMetric")]
    fn js_window_metric(which: u32) -> f64 {
        super::window_metric(which)
    }

    /// Ask the browser to go somewhere. Not part of the platform: it is what
    /// `location`'s setters and methods call.
    #[static_method(name = "__navigate")]
    fn js_navigate(href: String, replace: bool) -> Result<(), JsError> {
        if href.is_empty() {
            return Err(JsError::Type("navigation needs an address".to_owned()));
        }
        super::request_navigation(Navigation::Url { href, replace });
        Ok(())
    }

    /// Ask the browser to fetch this page again.
    #[static_method(name = "__reload")]
    fn js_reload() {
        super::request_navigation(Navigation::Reload);
    }

    /// Note that the page asked for an animation frame.
    ///
    /// Not part of the platform: `requestAnimationFrame` keeps its callbacks in
    /// JavaScript, where the collector can see them, and tells this so the
    /// browser can ask whether a frame is owed without entering the isolate to
    /// find out.
    /// `scrollTo` and its kin: where script asked the window to go.
    #[static_method(name = "__scrollTo")]
    fn js_scroll_to(x: f64, y: f64) {
        let finite = |value: f64| {
            if value.is_finite() {
                value.max(0.0)
            } else {
                0.0
            }
        };
        super::request_scroll(finite(x), finite(y));
    }

    /// An intersection or resize observer is watching, so the rendering step
    /// runs when what was drawn moves.
    #[static_method(name = "__geometryWanted")]
    fn js_geometry_wanted() {
        super::note_geometry_wanted();
    }

    /// A wheel listener was registered, so the wheel is reported first.
    #[static_method(name = "__wheelEventsWanted")]
    fn js_wheel_events_wanted() {
        super::note_wheel_events_wanted();
    }

    /// A scroll listener was registered, so scrolling is reported.
    #[static_method(name = "__scrollEventsWanted")]
    fn js_scroll_events_wanted() {
        super::note_scroll_events_wanted();
    }

    /// A listener for pointer movement was registered, so moves are sent.
    #[static_method(name = "__pointerMovesWanted")]
    fn js_pointer_moves_wanted() {
        super::note_pointer_moves_wanted();
    }

    #[static_method(name = "__frameRequested")]
    fn js_frame_requested() {
        super::note_frame_request();
    }

    #[getter(name = "documentElement")]
    fn js_document_element(&self) -> Result<Option<JsNode>, JsError> {
        element::first_element_child(self.node)
    }

    #[getter(name = "head")]
    fn js_head(&self) -> Result<Option<JsNode>, JsError> {
        let doc = self.node.doc;
        with_document(doc, |document| {
            tree::root_child_named(document, self.node.id, "head").map(|id| JsNode::new(doc, id))
        })
    }

    #[getter(name = "body")]
    fn js_body(&self) -> Result<Option<JsNode>, JsError> {
        let doc = self.node.doc;
        with_document(doc, |document| {
            tree::root_child_named(document, self.node.id, "body").map(|id| JsNode::new(doc, id))
        })
    }

    #[getter(name = "doctype")]
    fn js_doctype(&self) -> Result<Option<JsNode>, JsError> {
        let doc = self.node.doc;
        with_document(doc, |document| {
            document
                .children(self.node.id)
                .find(|child| tree::kind(document, *child) == Some(tree::Kind::Doctype))
                .map(|id| JsNode::new(doc, id))
        })
    }

    /// The text of the first `<title>`, with its white space stripped and
    /// collapsed (HTML §3.1.3).
    #[getter(name = "title")]
    fn js_title(&self) -> Result<String, JsError> {
        with_document(self.node.doc, |document| {
            let title = tree::descendants(document, self.node.id)
                .into_iter()
                .find(|id| {
                    document
                        .get(*id)
                        .and_then(|node| node.element())
                        .is_some_and(|element| {
                            &*element.name.local == "title"
                                && matches!(element.name.ns, ns!(html) | ns!(svg))
                        })
                });
            title.map_or_else(String::new, |title| {
                tree::child_text(document, title)
                    .split_ascii_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        })
    }

    #[setter(name = "title")]
    fn js_set_title(&mut self, value: String) -> Result<(), JsError> {
        let doc = self.node.doc;
        let owner = self.node.id;
        let head = with_document(doc, |document| {
            tree::root_child_named(document, owner, "head")
        })?;
        let Some(head) = head else {
            return Ok(());
        };
        with_document_mut(doc, |document| {
            let existing = document.children(head).find(|child| {
                document
                    .get(*child)
                    .and_then(|node| node.element())
                    .is_some_and(|element| &*element.name.local == "title")
            });
            let title = match existing {
                Some(title) => title,
                None => {
                    let mut mutator = DocumentMutator::new(document);
                    let created = mutator.create_element(
                        QualName::new(None, ns!(html), LocalName::from("title")),
                        Vec::new(),
                        None,
                        false,
                    );
                    mutator.append(head, created);
                    created
                }
            };
            tree::set_text_content(document, title, &value);
        })
    }

    /// The cookies this document may read (HTML §3.1.4).
    /// The page's cookies. A document script made has none, and keeps none
    /// that are written to it (HTML §3.1.4 "cookie-averse").
    #[getter(name = "cookie")]
    fn js_cookie(&self) -> Result<String, JsError> {
        Ok(if self.is_page()? {
            super::read_cookies()
        } else {
            String::new()
        })
    }

    /// Set one cookie, as a `Set-Cookie` line would (HTML §3.1.4).
    #[setter(name = "cookie")]
    fn js_set_cookie(&mut self, value: String) -> Result<(), JsError> {
        if self.is_page()? {
            super::write_cookie(&value);
        }
        Ok(())
    }

    /// The visibility of this page, including while it is being parsed.
    #[getter(name = "visibilityState")]
    fn js_visibility_state(&self) -> String {
        if super::is_hidden() {
            "hidden"
        } else {
            "visible"
        }
        .to_owned()
    }

    #[getter(name = "hidden")]
    fn js_hidden(&self) -> bool {
        super::is_hidden()
    }

    /// `"interactive"` starts at EOF; `"complete"` starts before window load.
    #[getter(name = "readyState")]
    fn js_ready_state(&self) -> Result<String, JsError> {
        // A document script made is complete as soon as it exists.
        Ok(if self.is_page()? {
            super::page_ready_state().to_owned()
        } else {
            "complete".to_owned()
        })
    }

    #[static_method(name = "__pageLoadStarting")]
    fn js_page_load_starting() {
        super::note_document_complete();
    }

    /// Stop a mutation observer observing anything. Not part of the
    /// platform: `MutationObserver.prototype.disconnect` calls it.
    #[method(name = "__disconnectMutations")]
    fn js_disconnect_mutations(&self, observer: u32) -> Result<(), JsError> {
        super::with_document_unmarked(self.node.doc, |document| {
            document.disconnect_mutations(observer);
        })
    }

    /// The nodes of the waiting mutation records — for each record its
    /// target, its previous and next sibling when it has them, then the
    /// added and the removed nodes — for `observer`, or for every observer
    /// when it is negative. Not part of the platform: read just before
    /// [`Self::js_take_mutations`] takes the records themselves.
    #[method(name = "__mutationNodes")]
    fn js_mutation_nodes(&self, observer: f64) -> Result<Vec<JsNode>, JsError> {
        let doc = self.node.doc;
        super::with_document(doc, |document| {
            let mut nodes = Vec::new();
            for record in document.peek_mutation_records() {
                if observer >= 0.0 && f64::from(record.observer) != observer {
                    continue;
                }
                nodes.push(JsNode::new(doc, record.target));
                nodes.extend(record.previous.map(|node| JsNode::new(doc, node)));
                nodes.extend(record.next.map(|node| JsNode::new(doc, node)));
                nodes.extend(record.added.iter().map(|node| JsNode::new(doc, *node)));
                nodes.extend(record.removed.iter().map(|node| JsNode::new(doc, *node)));
            }
            nodes
        })
    }

    /// Take the waiting mutation records, for `observer` or for every
    /// observer when it is negative, as ten strings each: observer, kind
    /// (0 child list, 1 attributes, 2 character data), attribute local name,
    /// attribute namespace, whether there is an old value, the old value,
    /// how many nodes were added, how many removed, whether there is a
    /// previous sibling, whether there is a next one. Not part of the
    /// platform.
    #[method(name = "__takeMutations")]
    fn js_take_mutations(&self, observer: f64) -> Result<Vec<String>, JsError> {
        super::with_document_unmarked(self.node.doc, |document| {
            let which = (observer >= 0.0).then_some(observer as u32);
            let mut fields = Vec::new();
            for record in document.take_mutation_records(which) {
                let (local, namespace) = record.attribute.unwrap_or_default();
                fields.extend([
                    record.observer.to_string(),
                    match record.kind {
                        otlyra_dom::MutationKind::ChildList => "0",
                        otlyra_dom::MutationKind::Attributes => "1",
                        otlyra_dom::MutationKind::CharacterData => "2",
                    }
                    .to_owned(),
                    local,
                    namespace,
                    if record.old_value.is_some() { "1" } else { "0" }.to_owned(),
                    record.old_value.unwrap_or_default(),
                    record.added.len().to_string(),
                    record.removed.len().to_string(),
                    if record.previous.is_some() { "1" } else { "0" }.to_owned(),
                    if record.next.is_some() { "1" } else { "0" }.to_owned(),
                ]);
            }
            fields
        })
    }

    /// The `<script>` element whose code is running, or `null` outside one.
    #[getter(name = "currentScript")]
    fn js_current_script(&self) -> Option<JsNode> {
        super::current_script().map(|element| JsNode::new(self.node.doc, element))
    }

    /// The right and bottom edge of everything the last frame laid out, in
    /// client coordinates.
    #[getter(name = "__otlyraExtent")]
    fn js_extent(&self) -> Result<Vec<f64>, JsError> {
        super::with_document_unmarked(self.node.doc, |document| {
            let (right, bottom) = document.laid_out_extent();
            vec![f64::from(right), f64::from(bottom)]
        })
    }

    /// Where the window is scrolled to, `[x, y]`.
    #[getter(name = "__otlyraScroll")]
    fn js_scroll(&self) -> Result<Vec<f64>, JsError> {
        super::with_document(self.node.doc, |document| {
            let (x, y) = document.scroll_position();
            vec![x, y]
        })
    }

    /// The focused element, or null; `activeElement` falls back to the body.
    #[getter(name = "__otlyraFocused")]
    fn js_focused(&self) -> Result<Option<JsNode>, JsError> {
        let doc = self.node.doc;
        super::with_document(doc, |document| {
            document
                .focused()
                .filter(|&node| document.get(node).is_some())
        })
        .map(|node| node.map(|node| JsNode::new(doc, node)))
    }

    /// The element a user-input event being dispatched by the browser is aimed
    /// at; read only by the glue's `__otlyraDispatchInput`.
    #[getter(name = "__otlyraInputTarget")]
    fn js_input_target(&self) -> Option<JsNode> {
        super::input_target().map(|element| JsNode::new(self.node.doc, element))
    }

    /// `"BackCompat"` in quirks mode, `"CSS1Compat"` otherwise (DOM §4.5).
    #[getter(name = "compatMode")]
    fn js_compat_mode(&self) -> Result<String, JsError> {
        with_document(self.node.doc, |document| {
            match document.quirks_mode() {
                html5ever::interface::QuirksMode::Quirks => "BackCompat",
                _ => "CSS1Compat",
            }
            .to_owned()
        })
    }

    #[getter(name = "children")]
    fn js_children(&self) -> Result<Vec<JsNode>, JsError> {
        element::children_of(self.node)
    }

    #[getter(name = "childElementCount")]
    fn js_child_element_count(&self) -> Result<u32, JsError> {
        element::child_element_count(self.node)
    }

    #[getter(name = "firstElementChild")]
    fn js_first_element_child(&self) -> Result<Option<JsNode>, JsError> {
        element::first_element_child(self.node)
    }

    #[getter(name = "lastElementChild")]
    fn js_last_element_child(&self) -> Result<Option<JsNode>, JsError> {
        element::last_element_child(self.node)
    }

    #[method(name = "getElementById", length = 1)]
    fn js_get_element_by_id(&self, id: String) -> Result<Option<JsNode>, JsError> {
        by_id(self.node, &id)
    }

    #[method(name = "querySelector", length = 1)]
    fn js_query_selector(&self, selector: String) -> Result<Option<JsNode>, JsError> {
        Ok(element::query(self.node, &selector, true)?
            .into_iter()
            .next())
    }

    #[method(name = "querySelectorAll", length = 1)]
    fn js_query_selector_all(&self, selector: String) -> Result<Vec<JsNode>, JsError> {
        element::query(self.node, &selector, false)
    }

    #[method(name = "getElementsByTagName", length = 1)]
    fn js_get_elements_by_tag_name(&self, name: String) -> Result<Vec<JsNode>, JsError> {
        element::by_tag_name(self.node, &name)
    }

    #[method(name = "getElementsByTagNameNS", length = 2)]
    fn js_get_elements_by_tag_name_ns(
        &self,
        ns: Option<String>,
        local: String,
    ) -> Result<Vec<JsNode>, JsError> {
        element::by_tag_name_ns(self.node, ns, &local)
    }

    #[method(name = "getElementsByClassName", length = 1)]
    fn js_get_elements_by_class_name(&self, names: String) -> Result<Vec<JsNode>, JsError> {
        element::by_class_name(self.node, &names)
    }

    #[method(name = "getElementsByName", length = 1)]
    fn js_get_elements_by_name(&self, name: String) -> Result<Vec<JsNode>, JsError> {
        element::by_name(self.node, &name)
    }

    /// An HTML element, its name lowercased (DOM §4.5 `createElement`).
    #[method(name = "createElement", length = 1)]
    fn js_create_element(&self, name: String) -> Result<JsNode, JsError> {
        if !is_valid_element_name(&name) {
            return Err(invalid_name(&name));
        }
        // An XML document keeps the name as written, and gives it the XHTML
        // namespace only if it is an XHTML document (DOM §4.5).
        let kind = with_document(self.node.doc, |document| {
            document.secondary_document(self.node.id).cloned()
        })?;
        let name = match kind {
            Some(kind) if !kind.is_html() => {
                let namespace = if kind.content_type == "application/xhtml+xml" {
                    ns!(html)
                } else {
                    ns!()
                };
                QualName::new(None, namespace, LocalName::from(name))
            }
            _ => QualName::new(None, ns!(html), LocalName::from(name.to_ascii_lowercase())),
        };
        self.create_element(name)
    }

    /// An element in any namespace — SVG, above all, where a framework builds
    /// every icon this way (DOM §4.5 `createElementNS`).
    #[method(name = "createElementNS", length = 2)]
    fn js_create_element_ns(
        &self,
        ns: Option<String>,
        qualified_name: String,
    ) -> Result<JsNode, JsError> {
        let namespace = match ns {
            Some(ns) if !ns.is_empty() => Namespace::from(ns),
            _ => ns!(),
        };
        let (prefix, local) = match qualified_name.split_once(':') {
            Some((prefix, local)) => (Some(prefix), local),
            None => (None, qualified_name.as_str()),
        };
        if !is_valid_element_name(local)
            || prefix.is_some_and(|prefix| !is_valid_attribute_name(prefix))
        {
            return Err(invalid_name(&qualified_name));
        }
        if prefix.is_some() && namespace == ns!() {
            return Err(tree::exception(
                "NamespaceError",
                format!("{qualified_name:?} has a prefix and no namespace"),
            ));
        }
        self.create_element(QualName::new(
            prefix.map(Prefix::from),
            namespace,
            LocalName::from(local),
        ))
    }

    #[method(name = "createTextNode", length = 1)]
    fn js_create_text_node(&self, data: String) -> Result<JsNode, JsError> {
        self.create(NodeData::Text(data.as_str().into()))
    }

    #[method(name = "createComment", length = 1)]
    fn js_create_comment(&self, data: String) -> Result<JsNode, JsError> {
        self.create(NodeData::Comment(data.as_str().into()))
    }

    #[method(name = "createDocumentFragment")]
    fn js_create_document_fragment(&self) -> Result<JsNode, JsError> {
        self.create(NodeData::Document)
    }

    /// A copy of `node` for this document (DOM §4.5). The page has one arena,
    /// so a node of ours is copied rather than translated.
    #[method(name = "importNode", length = 1)]
    fn js_import_node(&self, node: NodeRef, deep: Option<bool>) -> Result<JsNode, JsError> {
        same_document(self.node.doc, &node)?;
        let copy = with_document_mut(self.node.doc, |document| {
            let mut mutator = DocumentMutator::new(document);
            if deep.unwrap_or(false) {
                mutator.deep_clone(node.id)
            } else {
                mutator.shallow_clone(node.id)
            }
        })?;
        let copy = copy.ok_or_else(tree::gone)?;
        let owner = self.node.id;
        with_document_mut(self.node.doc, |document| {
            DocumentMutator::new(document).set_node_document(copy, owner);
        })?;
        Ok(JsNode::new(self.node.doc, copy))
    }

    /// Take `node` out of wherever it is, to be inserted elsewhere (DOM §4.5).
    #[method(name = "adoptNode", length = 1)]
    fn js_adopt_node(&self, node: NodeRef) -> Result<JsNode, JsError> {
        same_document(self.node.doc, &node)?;
        if with_document(self.node.doc, |document| document.is_document(node.id))? {
            return Err(tree::exception(
                "NotSupportedError",
                "a document cannot be adopted",
            ));
        }
        let owner = self.node.id;
        with_document_mut(self.node.doc, |document| {
            let mut mutator = DocumentMutator::new(document);
            mutator.detach(node.id);
            mutator.set_node_document(node.id, owner);
        })?;
        Ok(JsNode::new(self.node.doc, node.id))
    }
}

impl DocumentRef {
    /// Whether this is the page's document, rather than one script made.
    fn is_page(&self) -> Result<bool, JsError> {
        with_document(self.node.doc, |document| self.node.id == document.root())
    }

    fn create(&self, data: NodeData) -> Result<JsNode, JsError> {
        let (doc, owner) = (self.node.doc, self.node.id);
        with_document_mut(doc, |document| {
            let mut mutator = DocumentMutator::new(document);
            let created = mutator.create(data);
            mutator.set_node_document(created, owner);
            JsNode::new(doc, created)
        })
    }

    fn create_element(&self, name: QualName) -> Result<JsNode, JsError> {
        let (doc, owner) = (self.node.doc, self.node.id);
        // A `<template>` made by script has contents like a parsed one.
        let is_template = name.ns == ns!(html) && &*name.local == "template";
        with_document_mut(doc, |document| {
            let mut mutator = DocumentMutator::new(document);
            let contents = is_template.then(|| mutator.create(NodeData::Document));
            let created = mutator.create_element(name, Vec::new(), contents, false);
            mutator.set_node_document(created, owner);
            JsNode::new(doc, created)
        })
    }
}

/// The first element under `root` with this `id`, in tree order.
fn by_id(root: NodeRef, id: &str) -> Result<Option<JsNode>, JsError> {
    if id.is_empty() {
        return Ok(None);
    }
    with_document(root.doc, |document| {
        tree::descendants(document, root.id)
            .into_iter()
            .skip(1)
            .find(|candidate| document.attr(*candidate, "id") == Some(id))
            .map(|found| JsNode::new(root.doc, found))
    })
}

// ---------------------------------------------------- DocumentFragment

#[js_class(name = "DocumentFragment", feature = WEB, extends = NodeRef)]
impl DocumentFragmentRef {
    #[constructor]
    fn js_new() -> Result<DocumentFragmentRef, JsError> {
        Err(illegal_constructor("DocumentFragment"))
    }

    /// The host this fragment is the shadow root of, if it is one. Not part
    /// of the platform: `ShadowRoot.host` reads it.
    #[method(name = "__shadowHost")]
    fn js_shadow_host(&self) -> Result<Option<JsNode>, JsError> {
        let (doc, id) = (self.node.doc, self.node.id);
        with_document(doc, |document| {
            document
                .shadow_host_of(id)
                .map(|host| JsNode::new(doc, host))
        })
    }

    /// `"open"` or `"closed"` for a shadow root. Not part of the platform.
    #[method(name = "__shadowMode")]
    fn js_shadow_mode(&self) -> Result<Option<String>, JsError> {
        let id = self.node.id;
        with_document(self.node.doc, |document| {
            let host = document.shadow_host_of(id)?;
            document.shadow_root_of(host).map(|(_, mode)| {
                match mode {
                    otlyra_dom::ShadowMode::Open => "open",
                    otlyra_dom::ShadowMode::Closed => "closed",
                }
                .to_owned()
            })
        })
    }

    /// The text of the constructed style sheets this shadow root adopts. Not
    /// part of the platform: `adoptedStyleSheets` sets it.
    #[method(name = "__setAdoptedStyles")]
    fn js_set_adopted_styles(&self, text: String) -> Result<(), JsError> {
        let id = self.node.id;
        with_document_mut(self.node.doc, |document| {
            let texts = if text.is_empty() {
                Vec::new()
            } else {
                vec![text]
            };
            DocumentMutator::new(document).set_adopted_styles(id, texts);
        })
    }

    /// A shadow root's markup (DOM Parsing §3.1, on `ShadowRoot`).
    #[method(name = "__innerHTML")]
    fn js_fragment_inner_html(&self) -> Result<String, JsError> {
        with_document(self.node.doc, |document| {
            super::markup::serialize(document, self.node.id, false)
        })?
    }

    /// Replace a shadow root's children with what `html` parses to.
    #[method(name = "__setInnerHTML")]
    fn js_fragment_set_inner_html(&self, html: String) -> Result<(), JsError> {
        let id = self.node.id;
        with_document_mut(self.node.doc, |document| {
            super::markup::set_inner(document, id, &html)
        })?
    }

    #[method(name = "getElementById", length = 1)]
    fn js_get_element_by_id(&self, id: String) -> Result<Option<JsNode>, JsError> {
        by_id(self.node, &id)
    }

    #[method(name = "querySelector", length = 1)]
    fn js_query_selector(&self, selector: String) -> Result<Option<JsNode>, JsError> {
        Ok(element::query(self.node, &selector, true)?
            .into_iter()
            .next())
    }

    #[method(name = "querySelectorAll", length = 1)]
    fn js_query_selector_all(&self, selector: String) -> Result<Vec<JsNode>, JsError> {
        element::query(self.node, &selector, false)
    }

    #[getter(name = "children")]
    fn js_children(&self) -> Result<Vec<JsNode>, JsError> {
        element::children_of(self.node)
    }

    #[getter(name = "childElementCount")]
    fn js_child_element_count(&self) -> Result<u32, JsError> {
        element::child_element_count(self.node)
    }

    #[getter(name = "firstElementChild")]
    fn js_first_element_child(&self) -> Result<Option<JsNode>, JsError> {
        element::first_element_child(self.node)
    }

    #[getter(name = "lastElementChild")]
    fn js_last_element_child(&self) -> Result<Option<JsNode>, JsError> {
        element::last_element_child(self.node)
    }
}

// -------------------------------------------------------- DocumentType

#[js_class(name = "DocumentType", feature = WEB, extends = NodeRef)]
impl DocumentTypeRef {
    #[constructor]
    fn js_new() -> Result<DocumentTypeRef, JsError> {
        Err(illegal_constructor("DocumentType"))
    }

    #[getter(name = "name")]
    fn js_name(&self) -> Result<String, JsError> {
        self.field(|name, _, _| name)
    }

    #[getter(name = "publicId")]
    fn js_public_id(&self) -> Result<String, JsError> {
        self.field(|_, public_id, _| public_id)
    }

    #[getter(name = "systemId")]
    fn js_system_id(&self) -> Result<String, JsError> {
        self.field(|_, _, system_id| system_id)
    }
}

impl DocumentTypeRef {
    fn field(
        &self,
        pick: impl for<'a> FnOnce(&'a str, &'a str, &'a str) -> &'a str,
    ) -> Result<String, JsError> {
        with_document(self.node.doc, |document| {
            match document.get(self.node.id).map(|node| &node.data) {
                Some(NodeData::Doctype {
                    name,
                    public_id,
                    system_id,
                }) => Some(pick(name, public_id, system_id).to_owned()),
                _ => None,
            }
        })?
        .ok_or_else(tree::gone)
    }
}
