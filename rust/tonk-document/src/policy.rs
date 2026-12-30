use dialog_html::Html;
use dialog_notation::view::policy::{Policies, UI};

/// What the name of an element that comes with the application begins with.
const PREFIXES: [&str; 3] = ["tonk-", "ui-", "wa-"];

/// The page's own elements, but for the prefixed ones that read no hyphenated
/// attribute, and the hyphenated attributes each reads. No value of one is
/// run, put in the page as markup, or loaded.
///
/// An element that is not here and has none of the [`PREFIXES`] is taken for
/// somebody else's, and takes any attribute.
const LISTED: [(&str, &[&str]); 34] = [
    ("account-settings", &[]),
    ("agent-invite-controls", &[]),
    ("agent-prompt", &[]),
    ("blank-space", &[]),
    ("blob-media", &["content-type"]),
    ("code-editor", &[]),
    ("command-palette", &[]),
    ("drag-frame", &[]),
    ("hub-bar", &[]),
    ("hub-collection", &[]),
    ("hub-discover", &[]),
    ("hub-menu", &[]),
    ("hub-preferences", &[]),
    ("hub-row-task", &[]),
    ("inline-editable", &[]),
    ("join-paste", &[]),
    ("notebook-save", &[]),
    ("page-mount", &[]),
    ("personal-link", &[]),
    ("prose-editor", &["auto-focus"]),
    ("recovery-phrase-gate", &[]),
    ("resend-activation", &[]),
    ("space-access", &[]),
    ("space-actions", &[]),
    ("space-create", &[]),
    ("space-line", &[]),
    ("space-links", &[]),
    ("space-login", &[]),
    ("space-remove", &[]),
    ("tab-title", &[]),
    ("task-console", &[]),
    ("tree-inspector", &[]),
    ("vc-history", &[]),
    (
        "wa-copy-button",
        &["copy-label", "success-label", "error-label"],
    ),
];

/// What a view may draw on a page of the application. Whatever checks a
/// view, or draws one, goes by these, so that what one accepts the other
/// does too.
pub fn policies() -> Policies {
    let html = Html::default().owning(PREFIXES).and_then(|html| {
        LISTED.iter().try_fold(html, |html, (element, names)| {
            html.listing(element, names.iter().copied())
        })
    });
    Policies::new().with(UI, html.expect("each name listed may be"))
}

#[cfg(test)]
mod tests {
    use super::{LISTED, PREFIXES};
    use crate::tests::COMPONENTS;
    use std::collections::BTreeSet;
    use tonk_library::{PROFILE, SPACE};

    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_dedicated_worker);

    /// An element the library defines is one of the page's own: left out of
    /// the list, it would be taken for somebody else's.
    #[dialog_common::test]
    fn it_lists_each_element_the_library_defines() {
        let named = "(assert (tonk:element/";
        let documents = [SPACE, PROFILE, &COMPONENTS].concat();
        let defined: BTreeSet<_> = documents
            .iter()
            .flat_map(|file| tonk_library::document(file).unwrap().split(named).skip(1))
            .map(|rest| rest.split_whitespace().next().unwrap())
            .filter(|name| !PREFIXES.iter().any(|prefix| name.starts_with(prefix)))
            .collect();
        let listed = LISTED.iter().map(|(name, _)| *name);
        let listed: BTreeSet<_> = listed.filter(|name| *name != "wa-copy-button").collect();
        assert_eq!(defined, listed);
    }
}
