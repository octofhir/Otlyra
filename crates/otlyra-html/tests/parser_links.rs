use std::cell::RefCell;
use std::rc::Rc;

use otlyra_dom::{Document, DocumentMutator, NodeId, dump};
use otlyra_html::{
    ExternalSources, ScriptRunner, start_parse, start_parse_with_lazy_runner,
    start_parse_with_links,
};

#[test]
fn reports_only_html_links_in_the_ordinary_tree_without_changing_the_dom() {
    let markup = br#"<!doctype html><head>
        <!-- <link href=comment.css> -->
        <title><link href=title.css></title><style><link href=style.css></style>
        <noscript><link href=noscript.css></noscript>
        <template><link href=template.css></template>
        <script>const text = '<link href=script.css>';</script>
        <link href="first&amp;real.css">
        </head><body><svg><g><link href=foreign.css></link></g></svg>
        <section><template shadowrootmode=open><link href=shadow.css></template></section>
        <iframe srcdoc="<link href=frame.css>"></iframe>
        <textarea><link href=textarea.css></textarea>
        <link href=second.css>
        <link href="incomplete.css""#;
    let mut seen = Vec::new();
    let mut observed = start_parse_with_links(
        markup,
        Some("utf-8"),
        None,
        ExternalSources::new(),
        &mut |document, node| {
            assert_eq!(document.tree_root_of(node), document.root());
            seen.push(document.attr(node, "href").unwrap().to_owned());
        },
    );
    observed.parser.finish(&mut observed.document);
    let mut ordinary = start_parse(markup, Some("utf-8"), None, ExternalSources::new());
    ordinary.parser.finish(&mut ordinary.document);

    assert_eq!(seen, ["first&real.css", "second.css"]);
    assert_eq!(
        dump::serialize(&observed.document),
        dump::serialize(&ordinary.document)
    );
}

struct RewriteBase(Rc<RefCell<Vec<String>>>);

impl ScriptRunner for RewriteBase {
    fn run(&mut self, _: &str, _: NodeId, _: &mut Document) {
        self.0.borrow_mut().push("inline script".to_owned());
    }

    fn run_external(&mut self, _: &str, script: NodeId, document: &mut Document) {
        let parent = document.node(script).parent.unwrap();
        let base = document
            .children(parent)
            .find(|&node| document.attr(node, "href") == Some("/original/"))
            .unwrap();
        assert!(DocumentMutator::new(document).set_attr(base, "href", "/changed/"));
        self.0.borrow_mut().push("external script".to_owned());
    }
}

#[test]
fn links_are_reported_on_both_sides_of_a_real_parser_blocking_script() {
    let markup = b"<!doctype html><head><base href=/original/><link href=first.css>\
        <script src=blocking.js></script><link href=second.css>\
        <script>inline_probe()</script></head>";
    let events = Rc::new(RefCell::new(Vec::new()));
    let script_events = Rc::clone(&events);
    let mut observe = |document: &Document, node| {
        events.borrow_mut().push(format!(
            "{}{}",
            document.base_element_href().unwrap(),
            document.attr(node, "href").unwrap(),
        ));
    };
    let mut page = start_parse_with_links(
        markup,
        Some("utf-8"),
        Some(Box::new(RewriteBase(script_events))),
        ExternalSources::new(),
        &mut observe,
    );
    assert!(page.parser.blocked_on().is_some());
    assert_eq!(page.parser.scripts_seen(), 1);
    assert_eq!(&*events.borrow(), &["/original/first.css"]);

    page.parser
        .supply_script_with_links(&mut page.document, "rewrite_base()", &mut observe);
    assert!(page.parser.blocked_on().is_none());
    assert_eq!(page.parser.scripts_seen(), 2);
    page.parser.finish(&mut page.document);
    assert_eq!(
        &*events.borrow(),
        &[
            "/original/first.css",
            "external script",
            "/changed/second.css",
            "inline script",
        ]
    );
}

#[test]
fn the_character_after_a_link_is_not_treated_as_a_bom() {
    let mut page = start_parse_with_links(
        "<!doctype html><body><link href=a.css>\u{feff}right".as_bytes(),
        Some("utf-8"),
        None,
        ExternalSources::new(),
        &mut |_, _| {},
    );
    page.parser.finish(&mut page.document);
    assert!(dump::serialize(&page.document).contains("\u{feff}right"));
}

#[test]
fn stylesheet_discovery_precedes_the_creation_of_the_script_runner() {
    let order = Rc::new(RefCell::new(Vec::new()));
    let runner_order = Rc::clone(&order);
    let mut observe = |_: &Document, _: NodeId| order.borrow_mut().push("link".to_owned());
    let mut page = start_parse_with_lazy_runner(
        b"<!doctype html><link rel=stylesheet href=page.css><script>do_work()</script>",
        Some("utf-8"),
        Box::new(move || {
            runner_order.borrow_mut().push("create runner".to_owned());
            Box::new(RewriteBase(runner_order))
        }),
        ExternalSources::new(),
        Some(&mut observe),
    );
    assert!(page.parser.finish(&mut page.document).is_some());
    assert_eq!(
        &*order.borrow(),
        &["link", "create runner", "inline script"]
    );
}
