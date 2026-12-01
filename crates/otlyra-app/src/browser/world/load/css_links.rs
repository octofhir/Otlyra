//! Parser-discovered requests use the same table as normal stylesheet loads.

use otlyra_dom::Document;

use super::*;

impl PendingLoad {
    /// Start a CSS fetch once per URL and remember both successes and failures
    /// for the whole navigation. An owner that appears after the reply can
    /// still use that reply without another request.
    pub(super) fn ask_css(
        &mut self,
        fetcher: &mut Fetcher,
        tab: TabId,
        url: &str,
    ) -> Option<CssResult> {
        if let Some(result) = self.css_requests.get(url) {
            return Some(result.clone());
        }
        if self.sheets_asked >= STYLESHEET_LIMIT {
            return None;
        }
        let id = fetcher.request_for(tab.0, url, ResourceKind::Stylesheet);
        self.outstanding
            .entry(id)
            .or_default()
            .push(PendingResource::CssSource(url.to_owned()));
        self.sheets_asked += 1;
        self.css_requests
            .insert(url.to_owned(), CssResult::Loading(id));
        Some(CssResult::Loading(id))
    }

    pub(super) fn discover_stylesheet(
        &mut self,
        fetcher: &mut Fetcher,
        tab: TabId,
        here: &Url,
        document: &Document,
        node: NodeId,
    ) {
        let Some(href) = early_href(document, node) else {
            return;
        };
        if has_meta_policy(document) {
            return;
        }
        let base = crate::page::document_base_url(document, here);
        let Some(url) = resolve_css(here, &base, href) else {
            return;
        };
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return;
        }
        if self.ask_css(fetcher, tab, &url).is_some() {
            // The real parser has inserted the link. A base that is processed
            // later does not change the URL it was fetched from.
            self.parser_links.insert(node, (href.to_owned(), url));
        }
    }

    pub(super) fn apply_link(
        &mut self,
        node: NodeId,
        sheet: FetchedSheet,
        imports: &mut Vec<Import>,
    ) {
        imports.extend(Import::all_in(&sheet, 0, node));
        self.sources.borrow_mut().links.insert(node, sheet);
        self.styles_changed = true;
    }
}

impl PageWorld {
    /// Confirm the owners from the real parsed tree. Inline code may already
    /// have moved a link, changed its URL, or removed it: only current owners
    /// can use a response or block the first styled frame.
    pub(super) fn request_stylesheet_links(&mut self, tab: TabId) {
        let Some(slot) = self.slots.get_mut(&tab) else {
            return;
        };
        let (Some(page), Some(pending)) = (slot.page.as_ref(), slot.pending.as_mut()) else {
            return;
        };
        let document = page.document();
        let wanted = otlyra_css::cascade::stylesheet_links(document);
        report_limit(wanted.len(), STYLESHEET_LIMIT, "stylesheets");
        let wanted: Vec<_> = wanted
            .into_iter()
            .take(STYLESHEET_LIMIT)
            .filter_map(|link| {
                let uri = match pending.parser_links.get(&link.node) {
                    Some((href, url)) if early_href(document, link.node) == Some(href.as_str()) => {
                        Some(url.clone())
                    }
                    _ => resolve_css(page.url(), page.base_url(), &link.href),
                }?;
                Some((link.node, uri))
            })
            .collect();
        pending.parser_links.retain(|node, (href, _)| {
            early_href(document, *node) == Some(href.as_str()) && document.is_connected(*node)
        });
        let mut retired = HashSet::new();
        pending.links_asked.retain(|node, url| {
            let present = wanted
                .iter()
                .any(|(new_node, new_url)| node == new_node && url == new_url);
            if !present {
                retired.insert(*node);
            }
            present
        });
        if !retired.is_empty() {
            for resources in pending.outstanding.values_mut() {
                resources.retain(|resource| {
                    !matches!(resource, PendingResource::Stylesheet(node) if retired.contains(node))
                });
            }
            for owners in pending.import_owners.values_mut() {
                owners.retain(|owner| !retired.contains(owner));
            }
            let mut sources = pending.sources.borrow_mut();
            for node in retired {
                pending.styles_changed |= sources.links.remove(&node).is_some();
            }
        }

        let mut imports = Vec::new();
        for (node, url) in wanted {
            if pending.links_asked.contains_key(&node) {
                continue;
            }
            match pending.ask_css(&mut self.fetcher, tab, &url) {
                Some(CssResult::Loading(id)) => {
                    pending
                        .outstanding
                        .entry(id)
                        .or_default()
                        .push(PendingResource::Stylesheet(node));
                }
                Some(CssResult::Settled(Some(sheet))) => {
                    pending.apply_link(node, sheet, &mut imports)
                }
                Some(CssResult::Settled(None)) => {}
                None => continue,
            }
            pending.links_asked.insert(node, url);
        }
        self.request_imports(tab, imports);
    }
}

/// A network request has no URL fragment. Keep the original URL in the
/// cascade's import table; the spelling of an @import still matters there.
pub(super) fn css_request_key(mut url: Url) -> String {
    if matches!(url.scheme(), "http" | "https") {
        url.set_fragment(None);
    }
    url.into()
}

fn resolve_css(here: &Url, base: &Url, href: &str) -> Option<String> {
    let url = base.join(href.trim()).ok()?;
    PageWorld::may_reach(here.as_str(), &url).then(|| css_request_key(url))
}

fn early_href(document: &Document, node: NodeId) -> Option<&str> {
    // The existing loader still handles non-default attributes. In particular
    // this optimization must not start requests early for policy attributes
    // that the early path cannot implement.
    if ["crossorigin", "integrity", "referrerpolicy", "disabled"]
        .iter()
        .any(|attr| document.attr(node, attr).is_some())
    {
        return None;
    }
    if document.attr(node, "type").is_some_and(|kind| {
        let kind = kind.trim();
        !kind.is_empty() && !kind.eq_ignore_ascii_case("text/css")
    }) {
        return None;
    }
    let mut rel = document.attr(node, "rel")?.split_ascii_whitespace();
    if !rel
        .clone()
        .any(|part| part.eq_ignore_ascii_case("stylesheet"))
        || rel.any(|part| part.eq_ignore_ascii_case("alternate"))
    {
        return None;
    }
    let href = document.attr(node, "href")?.trim();
    (!href.is_empty()).then_some(href)
}

fn has_meta_policy(document: &Document) -> bool {
    let Some(html) = document.first_element_child(document.root()) else {
        return false;
    };
    document
        .children(html)
        .filter(|node| {
            document
                .node(*node)
                .element()
                .is_some_and(|element| &*element.name.local == "head")
        })
        .any(|head| {
            document.children(head).any(|node| {
                document.node(node).element().is_some_and(|element| {
                    &*element.name.local == "meta"
                        && document.attr(node, "http-equiv").is_some_and(|equiv| {
                            equiv.trim().eq_ignore_ascii_case("content-security-policy")
                        })
                })
            })
        })
}
