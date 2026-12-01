//! Constraint validation against parsed markup and dirty form state.

use otlyra_dom::form::{ChosenFile, invalid_controls, is_validated, validation_message, validity};
use otlyra_dom::{Document, NodeId};

fn parse(html: &str) -> Document {
    otlyra_html::parse(html.as_bytes(), Some("utf-8")).document
}

fn element(document: &Document, name: &str) -> NodeId {
    let mut stack = vec![document.root()];
    while let Some(node) = stack.pop() {
        if document.attr(node, "id") == Some(name) {
            return node;
        }
        stack.extend(document.children(node));
    }
    panic!("no element with ID {name}");
}

#[test]
fn validation_sees_live_group_state_and_fields_outside_the_form() {
    let mut document = parse(
        "<input id=other form=f required>
         <form id=f>
           <input id=left type=radio name=side required>
           <input id=right type=radio name=side>
           <input id=file type=file required value=not-a-file>
           <fieldset disabled>
             <legend><input id=legend required></legend>
             <input id=inside required>
           </fieldset>
           <input id=fixed required readonly>
         </form>",
    );
    let get = |name| element(&document, name);
    let (form, other, left, right, file, legend, inside, fixed) = (
        get("f"),
        get("other"),
        get("left"),
        get("right"),
        get("file"),
        get("legend"),
        get("inside"),
        get("fixed"),
    );
    assert!(!is_validated(&document, inside));
    assert!(!is_validated(&document, fixed));
    assert_eq!(
        invalid_controls(&document, document.form(), form),
        [other, left, right, file, legend],
    );
    document.form_mut().set_checkedness(right, true);
    document.form_mut().set_files(
        file,
        vec![ChosenFile {
            name: "test.txt".to_owned(),
            media_type: "text/plain".to_owned(),
            bytes: Vec::new(),
        }],
    );
    document
        .form_mut()
        .set_script_value(other, "Ada".to_owned());
    assert_eq!(invalid_controls(&document, document.form(), form), [legend]);
}

#[test]
fn only_the_placeholder_option_counts_as_missing_and_custom_errors_survive_reset() {
    let mut document = parse(
        "<form id=f>
           <select id=single required>
             <option id=placeholder value=''>Choose an item</option>
             <option id=empty value=''>A real empty answer</option>
           </select>
           <select id=list multiple required>
             <option value='' selected>A real empty answer</option>
           </select>
         </form>",
    );
    let form = element(&document, "f");
    let single = element(&document, "single");
    let list = element(&document, "list");
    let empty = element(&document, "empty");
    let placeholder = element(&document, "placeholder");
    assert!(validity(&document, document.form(), single).value_missing);
    assert!(!validity(&document, document.form(), list).value_missing);

    document.form_mut().set_selectedness(placeholder, false);
    document.form_mut().set_selectedness(empty, true);
    assert!(!validity(&document, document.form(), single).is_invalid());
    document
        .form_mut()
        .set_custom_error(single, "Choose again".to_owned());
    assert_eq!(
        validation_message(&document, document.form(), single),
        "Choose again"
    );

    document.reset_form(Some(form));
    let flags = validity(&document, document.form(), single);
    assert!(flags.value_missing);
    assert!(flags.custom_error);
    assert_eq!(
        validation_message(&document, document.form(), single),
        "Choose again"
    );
    document.form_mut().set_custom_error(single, String::new());
    assert_eq!(
        validation_message(&document, document.form(), single),
        "Fill in this field."
    );
}

#[test]
fn length_uses_user_edits_and_utf16_and_email_accepts_real_domain_labels() {
    let mut document = parse("<input id=t maxlength=1><input id=e type=email multiple>");
    let text = element(&document, "t");
    let email = element(&document, "e");
    document.form_mut().set_script_value(text, "🐟".to_owned());
    assert!(!validity(&document, document.form(), text).too_long);
    document.form_mut().set_value(text, "🐟".to_owned());
    assert!(validity(&document, document.form(), text).too_long);

    document
        .form_mut()
        .set_value(email, "ada@localhost, b@example.com".to_owned());
    assert!(!validity(&document, document.form(), email).type_mismatch);
    document
        .form_mut()
        .set_value(email, "ada@example.com, b@-example.com".to_owned());
    assert!(validity(&document, document.form(), email).type_mismatch);
}

#[test]
fn temporal_bounds_and_steps_use_calendar_units_and_wrap_midnight() {
    let mut document = parse(
        "<input id=date type=date min=2024-02-28 max=2024-03-01 step=2 value=2024-03-01>
         <input id=time type=time min=20:00 max=06:00 step=any value=02:00:00.025>
         <input id=week type=week min=2020-W53 step=2 value=2021-W02>
         <input id=month type=month step=3 value=2024-02>
         <input id=local type=datetime-local min=2024-02-29T23:59:59.500 step=0.25
                value=2024-03-01T00:00:00.25>",
    );
    let date = element(&document, "date");
    let time = element(&document, "time");
    let week = element(&document, "week");
    let month = element(&document, "month");
    let local = element(&document, "local");
    for field in [date, time, week, month, local] {
        assert!(!validity(&document, document.form(), field).is_invalid());
    }

    document
        .form_mut()
        .set_script_value(date, "2024-02-29".to_owned());
    assert!(validity(&document, document.form(), date).step_mismatch);
    document
        .form_mut()
        .set_script_value(date, "2024-03-02".to_owned());
    assert!(validity(&document, document.form(), date).range_overflow);
    document
        .form_mut()
        .set_script_value(time, "12:00".to_owned());
    let flags = validity(&document, document.form(), time);
    assert!(flags.range_underflow && flags.range_overflow);
    document
        .form_mut()
        .set_script_value(week, "2021-W01".to_owned());
    assert!(validity(&document, document.form(), week).step_mismatch);
    document
        .form_mut()
        .set_script_value(month, "2024-05".to_owned());
    assert!(!validity(&document, document.form(), month).is_invalid());
    document
        .form_mut()
        .set_script_value(month, "2024-06".to_owned());
    assert!(validity(&document, document.form(), month).step_mismatch);
    document
        .form_mut()
        .set_script_value(local, "2024-02-29T23:59:59.375".to_owned());
    let flags = validity(&document, document.form(), local);
    assert!(flags.range_underflow && flags.step_mismatch);
}
