use dialog_html::Html;
use dialog_notation::view::policy::{Policies, UI};

/// The hyphenated attributes each of the page's own elements reads. No value
/// of one is run, put in the page as markup, or loaded.
const LISTED: [(&str, &[&str]); 3] = [
    ("blob-media", &["content-type"]),
    ("prose-editor", &["auto-focus"]),
    (
        "wa-copy-button",
        &["copy-label", "success-label", "error-label"],
    ),
];

/// What a view may draw on a page of the application. Whatever checks a
/// view, or draws one, goes by these, so that what one accepts the other
/// does too.
pub fn policies() -> Policies {
    let html = LISTED
        .iter()
        .try_fold(Html::default(), |html, (element, names)| {
            html.listing(element, names.iter().copied())
        });
    Policies::new().with(UI, html.expect("each name listed may be"))
}
