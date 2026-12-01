//! Specified display and rendering use the same style parser.

use otlyra_css::cascade::{Viewport, computed_value, style_document};
use otlyra_css::cssom::{canonical_display, inline_display, replace_inline_display};

#[test]
fn display_values_serialize_to_the_same_value_used_by_the_cascade() {
    for (written, expected) in [
        ("FLOW /**/ BLOCK", "block"),
        ("flex inline", "inline-flex"),
        ("table inline", "inline-table"),
        ("list-item inline flow", "inline list-item"),
        ("INLINE GRID", "inline-grid"),
        ("grid block", "grid"),
        ("inherit", "inherit"),
        ("var(--layout)", "var(--layout)"),
    ] {
        assert_eq!(canonical_display(written).as_deref(), Some(expected));
    }

    let markup = b"<div id=d style='display: grid inline; color: red'></div>";
    let document = otlyra_html::parse(markup, Some("utf-8")).document;
    let node = otlyra_css::stylo_dom::select(&document, "#d").unwrap()[0];
    let styled = style_document(&document, Viewport::default());
    assert_eq!(
        computed_value(styled.style_of(node).unwrap(), "display").as_deref(),
        Some("inline-grid"),
    );
}

#[test]
fn display_edits_leave_other_declarations_and_reject_invalid_values() {
    let source =
        r#"content: "a;display: inline"; display: inline !important; color: blue; display: flex"#;
    assert_eq!(inline_display(source), Some(("inline".into(), true)));
    for invalid in [
        "bogus",
        "flex flex",
        "block; color: green",
        "grid !important",
    ] {
        assert!(replace_inline_display(source, invalid, false).is_none());
    }
    let edited = replace_inline_display(source, "grid inline", true).unwrap();
    assert_eq!(inline_display(&edited), Some(("inline-grid".into(), true)));
    assert!(edited.contains(r#"content: "a;display: inline";"#));
    assert!(edited.contains("color: blue;"));
    let removed = replace_inline_display(&edited, "", false).unwrap();
    assert_eq!(inline_display(&removed), None);
    assert!(removed.contains(r#"content: "a;display: inline";"#));
    assert!(removed.contains("color: blue;"));
}

#[test]
fn display_edits_keep_the_winning_declaration_in_cascade_order() {
    let changed = replace_inline_display(
        "display: inline; all: unset; display: flex",
        "grid inline",
        false,
    )
    .unwrap();
    assert!(changed.starts_with(" all: unset;"));
    let markup = format!("<div id=d style='{changed}'></div>");
    let document = otlyra_html::parse(markup.as_bytes(), Some("utf-8")).document;
    let node = otlyra_css::stylo_dom::select(&document, "#d").unwrap()[0];
    let styled = style_document(&document, Viewport::default());
    assert_eq!(
        computed_value(styled.style_of(node).unwrap(), "display").as_deref(),
        Some("inline-grid"),
    );
}
