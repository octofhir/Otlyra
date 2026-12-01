//! Specified values read and edited by inline CSSOM, rather than by layout.

use std::ops::Range;
use std::sync::OnceLock;

use cssparser::{Delimiter, ParseError, Parser, ParserInput};
use servo_arc::Arc;
use style::context::QuirksMode;
use style::properties::{
    LonghandId, PropertyDeclaration, PropertyDeclarationId, PropertyId, SourcePropertyDeclaration,
    parse_one_declaration_into, parse_style_attribute,
};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style_traits::ParsingMode;

fn display_longhand() -> PropertyDeclarationId<'static> {
    PropertyDeclarationId::Longhand(LonghandId::Display)
}

fn parser_base() -> &'static UrlExtraData {
    // Display has no relative URL syntax of its own.
    static BASE: OnceLock<UrlExtraData> = OnceLock::new();
    BASE.get_or_init(|| UrlExtraData(Arc::new(crate::cascade::about_blank())))
}

fn serialize(declaration: &PropertyDeclaration) -> Option<String> {
    let mut value = String::new();
    declaration.to_css(&mut value).ok()?;
    Some(value)
}

/// Parse a single display value using the same feature flags as the cascade
/// and serialize the result. Invalid or unsupported values are not accepted.
#[must_use]
pub fn canonical_display(value: &str) -> Option<String> {
    crate::cascade::enable_features();
    let mut declarations = SourcePropertyDeclaration::default();
    parse_one_declaration_into(
        &mut declarations,
        PropertyId::NonCustom(LonghandId::Display.into()),
        value,
        Origin::Author,
        parser_base(),
        None,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        CssRuleType::Style,
    )
    .ok()?;
    serialize(&declarations.drain().declarations.next()?)
}

/// Read the specified display value and its importance from a style attribute.
#[must_use]
pub fn inline_display(source: &str) -> Option<(String, bool)> {
    crate::cascade::enable_features();
    let block = parse_style_attribute(
        source,
        parser_base(),
        None,
        QuirksMode::NoQuirks,
        CssRuleType::Style,
    );
    let (value, importance) = block.get(display_longhand())?;
    Some((serialize(value)?, importance.important()))
}

/// Edit the display declaration only. Other declarations keep their source text,
/// even if Stylo discards an unknown declaration or a fallback during parsing.
/// Returns None for an invalid value or if there is nothing to update.
#[must_use]
pub fn replace_inline_display(source: &str, value: &str, important: bool) -> Option<String> {
    let replacement = if value.is_empty() {
        None
    } else {
        let value = canonical_display(value)?;
        Some(format!(
            "display: {value}{};",
            if important { " !important" } else { "" },
        ))
    };

    let spans = display_spans(source);
    let winner = replacement.as_ref().and_then(|_| {
        spans
            .iter()
            .enumerate()
            .filter_map(|(index, span)| {
                let (_, important) = inline_display(&source[span.clone()])?;
                Some((important, index))
            })
            .max()
            .map(|(_, index)| index)
    });
    let mut result = String::new();
    let mut copied = 0;
    for (index, span) in spans.into_iter().enumerate() {
        result.push_str(&source[copied..span.start]);
        if winner == Some(index)
            && let Some(replacement) = &replacement
        {
            // Keep the effective property's position, notably relative to
            // the all shorthand whose order can affect display.
            result.push_str(replacement);
        }
        copied = span.end;
    }

    result.push_str(&source[copied..]);
    if winner.is_none()
        && let Some(replacement) = replacement
    {
        if !result.trim().is_empty() {
            if !result.trim_end().ends_with(';') {
                result.push(';');
            }
            result.push(' ');
        }
        result.push_str(&replacement);
    }
    (result != source).then_some(result)
}

fn display_spans(source: &str) -> Vec<Range<usize>> {
    let mut input = ParserInput::new(source);
    let mut parser = Parser::new(&mut input);
    let mut spans = Vec::new();
    while !parser.is_exhausted() {
        let start = parser.position().byte_index();
        let is_display = parser
            .parse_until_after(Delimiter::Semicolon, |item| {
                let name = item.expect_ident_cloned()?;
                item.expect_colon()?;
                while item.next_including_whitespace_and_comments().is_ok() {}
                Ok::<_, ParseError<'_, ()>>(name.eq_ignore_ascii_case("display"))
            })
            .unwrap_or(false);
        if is_display {
            spans.push(start..parser.position().byte_index());
        }
    }
    spans
}
