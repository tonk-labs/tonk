//! Guest HTML a `<tonk-site>` writes into its sealed iframe.
//!
//! Split out as a pure string builder so the pre-stamp placeholders it
//! carries are covered by a native unit test — `site.rs` itself is
//! `wasm32`-only.

/// The guest document a `<tonk-site>` renders in its sealed iframe: the
/// `:tonk/site` display for `site`. (The guest runtime installs its relay
/// on the document at `start()`, so no wrapper element is needed.) The
/// concept is named by the relation it is stored under, which is what a
/// branch knows it by whatever its own documents call it.
///
/// The display carries `slot="loading"` / `slot="no-entity"` /
/// `slot="no-model"` placeholders.
/// There is a window (route match + stamp, ~1s) between the iframe booting
/// and the service worker stamping the tab's `:tonk/site` during which the
/// site entity exists on the branch but carries none of its required
/// attributes (`path`, `space`, `branch`, `concept`, …). A bare
/// `<tonk-display>` reads that as a concept mismatch and flashes its loud
/// `no-entity` diagnostic (the "Concept mismatch: required attribute
/// missing" dump). Slotting these makes the display project a quiet pulse
/// for that window instead — a provided `slot` suppresses the built-in loud
/// fallback — and the real view renders in place once the stamp lands.
///
/// `no-model` is the same shape of window, reached a different way: a
/// repository this device has not replicated answers every query with the
/// EMPTY SET (absence is a result, not a transport failure), so the
/// `:tonk/site` concept resolves to nothing and the display lands in
/// `no-model`. Unslotted, that renders the developer-facing "Model not
/// found — concept: tonk/site" dump at a reader who simply does not have
/// the space yet. The pulse is right because the state is genuinely
/// transient now: the subscription stays registered in the worker's
/// waiting room, so when the repo arrives the standing query delivers a
/// real frame and the view renders in place — no reload, no retry.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn guest_content(site: &str) -> String {
    format!(
        "<tonk-display entity='{site}' model='xyz.tonk/site'>\
         <div slot='loading' hidden class='site-pending'><span class='tonk-pulse' aria-hidden='true'></span></div>\
         <div slot='no-entity' hidden class='site-pending'><span class='tonk-pulse' aria-hidden='true'></span></div>\
         <div slot='no-model' hidden class='site-pending'><span class='tonk-pulse' aria-hidden='true'></span></div>\
         </tonk-display>"
    )
}

/// The path a `<tonk-site>` routes, of its `path` attribute: the branch root
/// where it has none.
///
/// The route table matches `/`-prefixed paths. A `{*rest}` span captured by a
/// route has NO leading slash (`/space/{id}/inspector` → `"inspector"`), so
/// one is prefixed or `match_route` finds nothing and the site stays unstamped.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn routed_path(attribute: Option<String>) -> String {
    let path = attribute.unwrap_or_default();
    match path.starts_with('/') {
        true => path,
        false => format!("/{path}"),
    }
}

/// The embedder's own `<style>` / `<link>` markup, hoisted into the guest
/// document ahead of its content.
///
/// A portal's styling is the EMBEDDER's opinion, not the element's: the
/// profile site and a space site are different surfaces that happen to
/// share some tokens. Light-DOM children let whoever mounts the site say
/// so in markup, instead of the host donating its whole app stylesheet to
/// every guest regardless of what that guest renders.
///
/// `outer_html` is each child's serialized markup, already filtered to the
/// tags a document head may carry. Emitted in source order, before the
/// content, so it applies from the first parsed node.
///
/// NOTE a hoisted `<link rel=stylesheet href=/…>` does NOT load in a guest
/// that carries a synthetic `<base>`: the relative href resolves against an
/// origin that does not exist, and the load errors. Inline `<style>` works
/// everywhere. Until resources are fetched over the bridge, a `<link>` here
/// is a declaration the guest cannot yet satisfy on its own.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn head_markup(outer_html: &[String]) -> String {
    outer_html.concat()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[dialog_common::test]
    fn it_routes_a_path_from_the_root() {
        assert_eq!(routed_path(None), "/");
        assert_eq!(routed_path(Some("inspector".into())), "/inspector");
        assert_eq!(routed_path(Some("/notes".into())), "/notes");
    }

    #[dialog_common::test]
    fn it_hoists_nothing_when_the_embedder_supplied_nothing() {
        assert_eq!(head_markup(&[]), "");
    }

    #[dialog_common::test]
    fn it_hoists_the_embedders_styles_in_source_order() {
        let markup = head_markup(&[
            "<style>a{color:red}</style>".to_owned(),
            "<style>b{color:blue}</style>".to_owned(),
        ]);
        assert_eq!(
            markup,
            "<style>a{color:red}</style><style>b{color:blue}</style>"
        );
    }

    #[dialog_common::test]
    fn it_mounts_the_site_display_for_the_given_entity() {
        let content = guest_content("site:abc");
        assert!(content.contains("entity='site:abc'"));
        assert!(content.contains("model='xyz.tonk/site'"));
    }

    #[dialog_common::test]
    fn it_slots_a_no_entity_placeholder_to_suppress_the_concept_mismatch_flash() {
        // The slot is what suppresses `<tonk-display>`'s loud `no-entity`
        // fallback during the pre-stamp window — without it the site flashes
        // the concept-mismatch dump before its attributes land.
        let content = guest_content("site:abc");
        assert!(content.contains(r#"slot='no-entity'"#));
    }

    #[dialog_common::test]
    fn it_slots_a_loading_placeholder_so_the_whole_window_reads_as_loading() {
        let content = guest_content("site:abc");
        assert!(content.contains(r#"slot='loading'"#));
        assert!(content.contains("class='tonk-pulse'"));
        assert!(!content.contains("wa-spinner"));
    }

    /// A repo this device has not replicated resolves `:tonk/site` to
    /// nothing, so the display lands in `no-model`. Unslotted that is a
    /// "Model not found — concept: tonk/site" dump shown to someone who
    /// just does not have the space; slotted, it is a pulse that heals
    /// itself when the waiting-room subscription delivers its first real
    /// frame.
    #[dialog_common::test]
    fn it_slots_a_quiet_placeholder_for_an_unreplicated_repository() {
        let content = guest_content("site:abc");
        assert!(content.contains(r#"slot='no-model'"#));
    }
}
