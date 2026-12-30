//! The library says to a person what it has always said to one.
//!
//! What each document reads as is tested where a document is run
//! (`tonk-document`). Here the views are read as the markup they draw, beside
//! the style sheets and the methods of the elements they stand on, and each
//! test names what of it a page is held to.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::LazyLock;

use dialog_corpus::Value;
use dialog_notation::{Syntax, parse_document};

/// What a space starts from, as [`shown`] writes it.
static SPACE: LazyLock<String> = LazyLock::new(|| {
    let mut out = shown(tonk_library::SPACE, &["core/", "tasks/"]);
    out.push_str(include_str!("../../tonk-core/assets/library/views.css"));
    out
});

/// What a profile starts from, as [`shown`] writes it: the hub.
static PROFILE: LazyLock<String> = LazyLock::new(|| {
    let mut out = shown(tonk_library::PROFILE, &["profile/"]);
    out.push_str(include_str!(
        "../../tonk-core/assets/library/profile-views.css"
    ));
    out
});

/// The library's file at `path`.
fn file(path: &str) -> &'static str {
    let mut files = tonk_library::files();
    let found = files.find(|(known, _)| *known == path);
    found.unwrap_or_else(|| panic!("the library has {path}")).1
}

/// `documents` as written, then each view they have under `view <relation>`
/// as the markup it draws, then every file under `scripts` under
/// `file <path>`.
fn shown(documents: &[&str], scripts: &[&str]) -> String {
    let mut out = String::new();
    for path in documents {
        let text = file(path);
        out.push_str(text);
        for form in parse_document(text).trees {
            let Syntax::Application(operator, operand) = &form else {
                continue;
            };
            if !matches!(&**operator, Syntax::Reference(name) if name == "view/html") {
                continue;
            }
            let head = operand.items.first().map(ToString::to_string);
            let _ = write!(out, "\nview {}\n", head.unwrap_or_default());
            for premise in &operand.items[1..] {
                if let Some(body) = drawn_by(premise) {
                    markup(body, &mut out);
                }
            }
            out.push_str("\nend view\n");
        }
    }
    let files = tonk_library::files();
    for (path, text) in files.filter(|(path, _)| scripts.iter().any(|at| path.starts_with(at))) {
        let _ = write!(out, "\nfile {path}\n{text}");
    }
    out
}

/// The markup of `(?view = [:div …])`.
fn drawn_by(premise: &Syntax) -> Option<&Syntax> {
    let Syntax::Application(_, operand) = premise else {
        return None;
    };
    let mut items = operand.items.iter();
    items.find(|item| matches!(item, Syntax::Tuple(_)))
}

/// `node` as HTML, a variable `?name` as `{name}`. An attribute that is a
/// variable alone is not quoted, one that is empty or `true` is its name.
fn markup(node: &Syntax, out: &mut String) {
    match node {
        Syntax::Constant(Value::String(text)) => out.push_str(text),
        Syntax::Variable(name) => {
            let _ = write!(out, "{{{name}}}");
        }
        Syntax::Tuple(items) => {
            let Some((tag, rest)) = items.split_first() else {
                return;
            };
            let Some(tag) = tag.as_label() else {
                return items.iter().for_each(|item| markup(item, out));
            };
            let _ = write!(out, "<{tag}");
            let rest = match rest.split_first() {
                Some((Syntax::Map(attributes), rest)) => {
                    for (name, value) in attributes {
                        attribute(name, value, out);
                    }
                    rest
                }
                _ => rest,
            };
            out.push('>');
            rest.iter().for_each(|child| markup(child, out));
            if !["br", "hr", "img", "input", "link", "meta"].contains(&tag) {
                let _ = write!(out, "</{tag}>");
            }
        }
        Syntax::Application(operator, operand) if matches!(&**operator, Syntax::Reference(name) if ["option", "distinct", "..."].contains(&&**name)) =>
        {
            operand.items.iter().for_each(|item| markup(item, out));
        }
        other => {
            let _ = write!(out, "{other}");
        }
    }
}

fn attribute(name: &Syntax, value: &Syntax, out: &mut String) {
    let _ = match name.as_label() {
        Some(name) => write!(out, " {name}"),
        None => write!(out, " {name}"),
    };
    let mut said = String::new();
    markup(value, &mut said);
    let _ = match value {
        Syntax::Constant(Value::Boolean(true)) => return,
        _ if said.is_empty() => return,
        _ if said.starts_with(['{', '('])
            && said.matches('{').count() == 1
            && said.ends_with(['}', ')']) =>
        {
            write!(out, "={said}")
        }
        _ => write!(out, "=\"{said}\""),
    };
}

/// What `text` has between `from` and `to`.
fn between<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let rest = text.split_once(from);
    let (_, rest) = rest.unwrap_or_else(|| panic!("the library has `{from}`"));
    rest.split(to).next().unwrap_or(rest)
}

/// The view that answers `relation`, as markup.
fn view<'a>(library: &'a str, relation: &str) -> &'a str {
    let head = library.lines().find(|line| {
        line.starts_with("view ") && line.split([' ', ')']).any(|part| part == relation)
    });
    let head = head.unwrap_or_else(|| panic!("a view answers `{relation}`"));
    between(library, head, "\nend view")
}

/// Every method of the element `tag`, one after another.
fn element(library: &str, tag: &str) -> String {
    let at = format!("/{tag}/");
    let files = library.split("\nfile ").skip(1);
    files
        .filter(|text| text.lines().next().unwrap_or("").contains(&at))
        .collect()
}

/// The page the views are drawn in.
const PAGE: &str = include_str!("../../tonk-ui/index.html");
const GOOEY_LOOK: &str = include_str!("../../tonk-core/assets/library/gooey/tonk-look.css");
const GOOEY_HUB: &str = include_str!("../../tonk-core/assets/library/gooey/in-browser/hub.css");
/// gooey's line under a space, vendored beside the hub, and in-agent's line
/// it builds on.
const GOOEY_SPACE_LINE: &str =
    include_str!("../../tonk-core/assets/library/gooey/in-browser/space-line.css");
const GOOEY_IN_AGENT: &str =
    include_str!("../../tonk-core/assets/library/gooey/in-agent/in-agent.css");
/// gooey's task-page sheets, vendored beside the library.
const TASK_PAGES_CSS: &str =
    include_str!("../../tonk-core/assets/library/gooey/in-browser/fabb-pages.css");
const TASK_FORMS_CSS: &str =
    include_str!("../../tonk-core/assets/library/gooey/in-browser/fabb-forms.css");

fn css_rule<'a>(document: &'a str, selector: &str) -> &'a str {
    document
        .split(selector)
        .nth(1)
        .and_then(|css| css.split('}').next())
        .unwrap_or_else(|| panic!("profile library must contain the `{selector}` rule"))
}

/// The switcher row binds the handle a command can actually act on.
///
/// The command carries `handle`, read off the button's `data-handle`,
/// which the row fills from the DURABLE `xyz.tonk.roster/name`. Binding
/// the label instead would look identical on screen and fail at the
/// worker, which validates the handle against the roster — so this pins
/// which field the button carries, not merely that it carries one.
#[dialog_common::test]
fn it_switches_profiles_by_handle_not_by_label() {
    let row = PROFILE
        .split("data-handle=")
        .nth(1)
        .expect("the switcher row must bind a handle");
    let bound = row.split_whitespace().next().unwrap_or_default();
    assert_eq!(
        bound, "{name}",
        "the handle must come from the durable roster name, not the overlay label",
    );
    assert!(
        PROFILE.contains(":tonk/switch-profile!"),
        "the row must dispatch the switch command",
    );
}

/// The account cell offers to link one when no account is linked.
///
/// A fact-backed label renders nothing when its fact is absent, and an
/// empty account cell is unusable: that cell IS how an account gets
/// linked, so a person with none would have nothing to click.
///
/// The slot is `empty`, not `no-entity`. The display runs in directory
/// mode here — no `entity=` — where an absent row is "empty"; the
/// `no-entity` slot never shows without an entity to be absent. Both
/// spellings look right and only one renders, which is why this pins
/// the one that does.
#[dialog_common::test]
fn it_offers_to_link_an_account_when_none_is() {
    // The label mounts, not every account-name display: the settings
    // pane renders the same fact through the `editable` facet, which is
    // a field to type in rather than a cell to click, and offering to
    // link an account there would be a second, worse door.
    let mounts: Vec<&str> = PROFILE
        .match_indices("<span data-account-label>")
        .map(|(at, _)| {
            let rest = &PROFILE[at..];
            rest.split("</tonk-display>").next().unwrap_or(rest)
        })
        .collect();
    assert_eq!(
        mounts.len(),
        1,
        "one hub page carries the account label, whichever path it is on",
    );
    for mount in mounts {
        assert!(
            mount.contains(r#"<span slot="empty">add an account</span>"#),
            "an unlinked account must still offer the link; got {mount}",
        );
    }
}

/// The hub keeps the handles its e2e suite drives it by.
///
/// These are `data-*` attributes with no styling or behaviour attached:
/// their whole job is to be findable from outside the view. Rewriting
/// the bar's markup dropped four of them at once, and each one only
/// surfaced as a separate e2e failure a full run apart.
///
/// Listed here rather than left to the browser suite because a unit
/// test says which handle vanished in seconds, where the e2e says only
/// that something timed out after half a minute.
#[dialog_common::test]
fn it_keeps_the_handles_the_suite_drives_the_hub_by() {
    for handle in [
        "data-account-trigger",
        "data-account-label",
        "data-return-spaces",
        "data-settings-name",
        "data-settings-email",
        "data-settings-passkey-device",
    ] {
        // Matched as a real attribute, not anywhere in the text: a
        // comment naming the handle would otherwise satisfy this, which
        // is exactly how the first version of this test passed while
        // the attribute was gone.
        let attribute = format!("{handle} ");
        let attribute_last = format!("{handle}>");
        assert!(
            PROFILE.contains(&attribute)
                || PROFILE.contains(&attribute_last)
                || PROFILE.contains(&format!("{handle}\n")),
            "`{handle}` is how the suite finds this control; without it the \
             test times out rather than saying what moved",
        );
    }
}

/// With no account, the account page raises the signup itself.
///
/// The bar's cells are links, so the page they lead to is the only
/// door to linking an account; a version that merely showed an empty
/// panel would strand a new browser with nothing to click.
#[dialog_common::test]
fn it_raises_the_signup_from_an_unlinked_account_cell() {
    let panel = element(&PROFILE, "account-settings");
    assert!(
        panel.contains("unlinked.js\n"),
        "the panel must be able to tell whether an account is linked",
    );
    assert!(
        panel.contains("self.link('needs-account');"),
        "and raise the ceremony in place when none is",
    );
    assert!(
        PROFILE.contains("<span data-account-name data-of={this}>{name}</span>"),
        "the account name needs a directory facet, or the bar's label is the display's default notation",
    );
    // What the marker renders, and that it renders nothing for a profile
    // with no link row, is answered by rendering it (`tonk_display::view`);
    // here only the model the bar reads is pinned down.
    assert!(
        PROFILE.contains("(concept :account/link :the xyz.tonk.account/link"),
        "linked is device state the worker publishes, not a fact read off the branch",
    );
}

/// The account menu's behaviour is branch data, not Rust.
///
/// Roving focus, Escape and focus restoration are DOM work with no fact
/// behind them, which is why they stayed in the element while the bar's
/// contents became views. An element's methods are where that kind of
/// behaviour goes instead.
///
/// The concept is repeated in this library on purpose: the hub is
/// sealed to the profile meta branch and resolves a definition by
/// querying THIS branch, so one that lives only in core.clj cannot be
/// reached. This asserts the copy is here, because without it the tag
/// renders inert and the menu silently stops responding to keys.
#[dialog_common::test]
fn it_carries_the_row_task_element_on_the_branch_that_renders_it() {
    assert!(
        PROFILE.contains("(concept :element/method "),
        "the element concept must be seeded on the profile branch, not only in core.clj",
    );
    assert!(
        PROFILE.contains(":name/referent tonk:element/hub-row-task"),
        "the row task's behaviour must be defined as branch data",
    );
    assert!(
        PROFILE.contains("<hub-row-task"),
        "the space row must render the task",
    );
}

/// The menu's methods do not shadow a view's `show`.
///
/// One word meaning a dictionary of templates in one half of the file
/// and "reveal the menu" in the other is a trap for whoever reads it
/// next.
#[dialog_common::test]
fn it_names_the_menu_methods_open_and_close() {
    let menu = element(&PROFILE, "hub-menu");
    assert!(menu.contains("/open.js\n"), "the menu opens with `open`");
    assert!(menu.contains("/close.js\n"), "and closes with `close`");
    assert!(
        menu.contains("event.target?.closest?.('tonk-dialog')?.open"),
        "an open nested modal must own Escape before its menu ancestor",
    );
    assert!(
        !menu.contains("/show.js\n") && !menu.contains("/hide.js\n"),
        "`show` belongs to views; the menu must not borrow it",
    );
}

/// The account bar renders its name from facts.
///
/// The bar used to be markup an element painted from a fetch, which is
/// why "a signup is up" had to live on the document body: the route view
/// re-renders whenever profile facts land, replacing the element
/// mid-ceremony. Rendering from facts is what removes that problem
/// rather than working around it.
#[dialog_common::test]
fn it_renders_the_account_bar_from_facts() {
    assert!(
        PROFILE.contains(r#"model=":xyz.tonk.account/name""#),
        "the account bar must render `tonk:account/name` as a display, not paint it",
    );
    assert!(
        PROFILE.contains("xyz.tonk.ceremony/state"),
        "ceremony progress must be a fact the bar can read, not element state",
    );
}

/// Keep the profile command schema compatible without exposing account
/// switching or profile creation in settings.
#[dialog_common::test]
fn it_retains_the_profile_command_without_a_settings_switcher() {
    assert!(
        PROFILE.contains("(concept :tonk/add-profile :the xyz.tonk/add-profile :as {:time float})")
    );
    assert!(!PROFILE.contains(":onclick {:assert (:account/add!"));
    assert!(!PROFILE.contains("class=\"settings-panel switch-panel\""));
}

/// The overlay fields the switcher renders are declared as its concept's
/// fields, so a missing one is a compile-time error rather than a blank row.
#[dialog_common::test]
fn it_declares_every_field_the_switcher_renders() {
    for attribute in [
        "xyz.tonk.roster/name",
        "xyz.tonk.roster/label",
        "xyz.tonk.roster/provider",
        "xyz.tonk.roster/active",
    ] {
        assert!(
            PROFILE.contains(attribute),
            "the switcher concept must declare `{attribute}`",
        );
    }
}

#[dialog_common::test]
fn it_titles_a_downloading_space_from_the_directory_name() {
    let downloading = view(&PROFILE, ":space-view/downloading");

    assert!(
        downloading.contains(r#"<tab-title text="{name} — Tonk"></tab-title>"#),
        "the downloading view must use the available directory name for the browser tab",
    );
}

/// Form controls expose their submitted value at `.value` (a
/// `RadioNodeList` included). Nothing else on an `<input>` is a value
/// slot, so a read path ending anywhere else resolves to `undefined`.
const FORM_CONTROL_PROPERTIES: &[&str] = &["value"];

/// The read-path prefix that addresses a named control inside the
/// submitting form.
const FORM_CONTROL_PREFIX: &str = "dom.event.current-target.elements.";

/// Every `elements.<name>/<leaf>` read path in `document` must end at a
/// property a form control actually has.
///
/// The event extractor walks the path against the live form and aborts
/// the WHOLE command when a leaf resolves to `undefined`
/// (`ExtractError::UnresolvedField`) — no claim posted, no
/// `preventDefault`, a dead button with only a console warning. A leaf
/// typo is therefore silent at seed time and fatal at click time, which
/// is what this catches. The trap is naming the field and its leaf
/// after the same thing (`revocation/revocation-url`): the leaf is a JS
/// property, not a label.
/// The space chrome takes a branch that does not carry `tonk:repository`
/// for a space this device has not replicated, and hides the site behind
/// the absent-space panel. The profile's own repository is addressed as
/// a space by its DID and its branch carries this library, so the
/// concept has to be declared here or `/space/<profile did>` answers
/// "open this space" over a repository that loaded.
#[dialog_common::test]
fn it_declares_the_repository_concept_the_space_chrome_resolves() {
    let chrome = "<tonk-display with=\"{space-branch}@{space-repo}\" entity={space-repo} model=\":xyz.tonk/repository\" view=\"title\">";
    assert!(
        PROFILE.contains(chrome),
        "the space chrome decides a space is here by resolving `tonk:repository`"
    );
    let declared = PROFILE.contains("(concept :repo/name :the xyz.tonk.repo/name");
    assert!(
        declared,
        "the profile library must declare `tonk:repository` over `xyz.tonk.repo/name`, \
         or its own repository reads as a space that has not arrived"
    );
    assert!(
        !view(&PROFILE, ":repository-view/title").is_empty(),
        "the chrome asks for the `title` view; without it the display reports `no-view`"
    );
}

fn assert_form_reads_resolve(label: &str, document: &str) {
    for (index, _) in document.match_indices(FORM_CONTROL_PREFIX) {
        let rest = &document[index + FORM_CONTROL_PREFIX.len()..];
        let identifier = rest
            .split(|c: char| c.is_whitespace() || c == '"' || c == '\'')
            .next()
            .unwrap_or_default();
        let Some((control, leaf)) = identifier.split_once('/') else {
            panic!("{label}: `{FORM_CONTROL_PREFIX}{identifier}` names no property to read");
        };
        assert!(
            FORM_CONTROL_PROPERTIES.contains(&leaf),
            "{label}: `{FORM_CONTROL_PREFIX}{control}/{leaf}` reads \
             `form.elements.{control}.{}` — not a form-control property, so \
             the command aborts unresolved on submit",
            kebab_to_camel(leaf),
        );
    }
}

/// The event layer camel-cases every path segment at read time; mirror it
/// so the failure message names the property the browser would look for.
fn kebab_to_camel(segment: &str) -> String {
    let mut camel = String::with_capacity(segment.len());
    let mut upper = false;
    for c in segment.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            camel.extend(c.to_uppercase());
            upper = false;
        } else {
            camel.push(c);
        }
    }
    camel
}

#[dialog_common::test]
fn it_reads_form_controls_at_properties_they_have() {
    assert_form_reads_resolve("the space's library", &SPACE);
    assert_form_reads_resolve("the profile's library", &PROFILE);
}

#[dialog_common::test]
fn it_leaves_network_bearing_space_bindings_unquoted() {
    assert!(
        PROFILE.contains("space={space-repo}"),
        "the FAB space binding must be resolved by the renderer"
    );
    assert!(
        !PROFILE.contains("space=\"{space-repo}\""),
        "a quoted binding can reach membership fetches unresolved"
    );
}

#[dialog_common::test]
fn it_defaults_the_space_alias_to_blank_in_core() {
    assert!(
        SPACE.contains("(assert (id:tonk/space :seed/name! {:entity :xyz.tonk/blank}))"),
        "a space's home is the blank page until it is given another",
    );
}

#[dialog_common::test]
fn a_blank_space_waits_for_explicit_agent_invitation_intent() {
    let blank = view(&SPACE, ":blank-view/ui");
    assert!(blank.contains("class=\"blank-canvas\""));
    assert!(!blank.contains("tonk:agent-handoff"));
    assert!(!blank.contains("page-mount"));
    assert!(!blank.contains("Generating link"));
}

#[dialog_common::test]
fn it_distinguishes_leaving_from_deleting_a_space() {
    let rendered_words = PROFILE.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        rendered_words
            .contains("Leave {name}? This removes the space and its local data from this device."),
        "the Hub must call a joined-space removal leaving",
    );
    assert!(
        rendered_words
            .contains("You'll need another invite link to join again. Other members keep access."),
        "the leave confirmation must explain how access is recovered and who keeps it",
    );
    assert!(
        rendered_words.contains("data-space-provider={provider}"),
        "the Hub must expose hosted ownership to the action component",
    );
    assert!(
        rendered_words.contains("data-space-founded={founded-at}"),
        "the Hub must distinguish a local-only creation from a joined space",
    );
}

#[dialog_common::test]
fn it_uses_the_inline_question_for_hub_space_removal() {
    for contract in [
        "<space-remove ",
        "data-space-remove-open",
        "class=\"hub-ask\" data-space-remove-dialog",
        "data-row-cancel",
        "type=\"submit\" form=\"remove-{subject}\"",
    ] {
        assert!(
            PROFILE.contains(contract),
            "Hub removal must preserve the shared dialog contract `{contract}`"
        );
    }
    for rejected in [
        ".rm-radio",
        "class=\"rm-radio\"",
        "class=\"mscrim\"",
        "role=\"alertdialog\"",
        "for=\"rm-",
    ] {
        assert!(
            !PROFILE.contains(rejected),
            "Hub removal must not retain `{rejected}`"
        );
    }
}

#[dialog_common::test]
fn it_keeps_keyboard_focus_visible_on_inverted_hub_controls() {
    assert!(
        PROFILE.contains("box-shadow:inset 0 0 0 2px var(--on-ink), inset 0 0 0 4px var(--ink);"),
        "Hub focus rings need both palette poles so selected and ordinary controls stay visible",
    );
}

/// The body of the `<tonk-display>` opened by `opening`, up to the close
/// that matches it rather than the first close of a display nested in it.
fn display_body<'a>(source: &'a str, opening: &str) -> Option<&'a str> {
    let body = source.split_once(opening)?.1;
    let mut depth = 1usize;
    let mut at = 0;
    while depth > 0 {
        let rest = &body[at..];
        let open = rest.find("<tonk-display");
        let close = rest.find("</tonk-display>")?;
        match open {
            Some(open) if open < close => {
                depth += 1;
                at += open + "<tonk-display".len();
            }
            _ => {
                depth -= 1;
                if depth == 0 {
                    return Some(&body[..at + close]);
                }
                at += close + "</tonk-display>".len();
            }
        }
    }
    None
}

#[dialog_common::test]
fn it_hides_space_absence_slots_before_display_initialization() {
    let chrome = display_body(
        &PROFILE,
        "<tonk-display with=\"{space-branch}@{space-repo}\" entity={space-repo} model=\":xyz.tonk/repository\" view=\"title\">",
    )
    .expect("space chrome must contain its repository title display");
    for slot in ["no-model", "no-entity", "no-view"] {
        let marker = format!("slot=\"{slot}\"");
        let attributes = chrome
            .split(&marker)
            .nth(1)
            .and_then(|source| source.split('>').next())
            .expect("space fallback slot must exist");
        assert!(
            attributes.split_whitespace().any(|attr| attr == "hidden"),
            "{slot} must start hidden: light-DOM slots can paint before the display initializes"
        );
    }
}

#[dialog_common::test]
fn it_recovers_from_every_absent_space_directory_state() {
    let directory_probe = display_body(
        &PROFILE,
        "<tonk-display with=\"{profile-branch}@profile:tonk\" entity={space-repo} model=\":xyz.tonk/space\" view=\"downloading\">",
    )
    .expect("absent-space chrome must consult the profile directory");

    for state in ["no-model", "no-entity"] {
        assert!(
            directory_probe.contains(&format!(r#"slot="{state}" hidden"#)),
            "an absent profile directory row must render recovery for `{state}`"
        );
    }
    assert_eq!(
        directory_probe.matches("New to this space?").count(),
        2,
        "both absence states must explain how to obtain an invite link"
    );
    assert_eq!(
        directory_probe
            .matches("from <strong>share</strong>")
            .count(),
        2,
        "both absence states must say where an invite link comes from"
    );
    assert_eq!(
        directory_probe
            .matches("<space-login data-signed-out-only>")
            .count(),
        2,
        "both absence states must offer sign-in recovery while signed out"
    );
    assert!(
        !directory_probe.contains("you don't have access"),
        "missing local state is not proof of denied access"
    );
}

#[dialog_common::test]
fn it_styles_the_absent_space_as_tonk_edge_chrome() {
    let absent = PROFILE
        .split("/* The absent-space state")
        .nth(1)
        .and_then(|source| source.split("/* Keyed off the display's own state").next())
        .expect("profile library must contain the absent-space style block");
    for contract in [
        "--edge-page:#e8e6e4",
        "--edge-ink:#38182a",
        "--edge-page:#161313",
        "--edge-ink:#e2dfdd",
        "font-family:'IBM Plex Sans Condensed'",
        "box-shadow:0 0 0 1px var(--edge-ring)",
        "min-height:44px",
        "transition-property:scale",
    ] {
        assert!(
            absent.contains(contract),
            "the absent-space state must preserve the Tonk edge contract `{contract}`"
        );
    }
    assert!(
        !absent.contains("var(--wa-color-brand-fill-loud)"),
        "the absent-space action must not retain the outdated Web Awesome pill skin"
    );
    assert!(
        css_rule(absent, ".space-unknown-statement {").contains("color:var(--edge-ink)"),
        "the absent-space statement must override the global heading skin with local mode ink"
    );
    for contract in [
        "padding:48px 16px 80px",
        ".space-unknown-mast { position:relative; display:block; width:132px;",
        "margin:0 auto 56px",
        ".space-unknown-wall { width:min(576px, 100%); margin:0 auto;",
    ] {
        assert!(
            absent.contains(contract),
            "the absent-space state must use the shared upper-page geometry `{contract}`"
        );
    }
    for contract in [
        "class=\"space-unknown-mast\"",
        "class=\"space-unknown-wall\"",
        "open this space",
        // What a visit to a space that keeps no public ticket ends on.
        "this space is private",
        "class=\"space-unknown-back\" href=\"/\">go to home",
        "<space-login data-signed-out-only><button type=\"button\"",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the absent-space markup must preserve `{contract}`"
        );
    }
    // Downloading has one narrator. Both missing-directory states offer
    // sign-in and invite guidance. A space that is merely still arriving
    // must never be sent through either recovery path.
    assert_eq!(
        PROFILE.matches("class=\"space-unknown-narrator\"").count(),
        1,
        "the absent-space panel must explain downloading"
    );
    // A space only an update can bring does not open by itself.
    for contract in [
        "<ui-sync-status headless hidden with=\"main@{subject}\">",
        ".space-unknown-wall[data-sync-status=\"sync:outdated\"] [data-arriving]",
        "<span data-outdated>{name} needs an app update</span>",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the downloading panel must say when only an update helps: `{contract}`"
        );
    }
    // The two absence walls are task pages (gooey in-browser/PAGES.md):
    // a sheet, the login and invite recovery, and a way on.
    assert_eq!(
        PROFILE
            .matches("<div class=\"fabb-page space-private\">")
            .count(),
        2,
        "both absence states must be task-page walls"
    );
    assert_eq!(
        PROFILE
            .matches("<div class=\"fabb-actions\"><a href=\"/\">your spaces</a><space-login data-signed-out-only><button type=\"button\">sign in</button></space-login></div>")
            .count(),
        2,
        "both absence walls must offer your spaces and sign in"
    );
    // Signed in, a wall does not ask to sign in: each reads the hub's
    // own account-link marker, and the sign-in sentence and button go.
    assert_eq!(
        PROFILE
            .matches("<tonk-display with=\"{profile-branch}@profile:tonk\" model=\":xyz.tonk.account/link\" view=\"label\" hidden>")
            .count(),
        2,
        "both absence walls must know whether this device holds the account"
    );
    assert_eq!(
        PROFILE
            .matches("<p data-signed-out-only>Already use this space? Sign in with your account.")
            .count(),
        2
    );
    assert!(PROFILE.contains(
        ".space-unknown .space-private:has([data-account-linked]) [data-signed-out-only] { display:none; }"
    ));
    // A ticket link's join runs on a task page too: its failure wall sits
    // under the logotype on the page's ground, not bare in the panel.
    let join_page = PROFILE
        .split("<div class=\"fabb-page space-join\">")
        .nth(1)
        .and_then(|tail| tail.split("</div>").next())
        .expect("the space route's join sits in a task page");
    assert!(join_page.contains("<header class=\"fabb-top\"><svg class=\"fabb-logo\""));
    assert!(
        join_page
            .contains("<tonk-display class=\"join-status-slot\" model=\":xyz.tonk.join/status\">")
    );
    for contract in [
        ".space-unknown .space-join:not(:has(.join-status)) { display:none; }",
        ".space-unknown:has(.space-join .join-status) { padding:0; }",
        ".space-unknown .space-join :is(tonk-display, tonk-view, .join-card-wrap, .join-status) { display:contents; }",
    ] {
        assert!(PROFILE.contains(contract), "missing `{contract}`");
    }
    assert!(
        PROFILE.contains("model=\":xyz.tonk/space\" view=\"downloading\""),
        "the absent-space panel must consult the directory row before accusing the link"
    );
    assert!(
        !PROFILE.contains("you don't have this spot") && !PROFILE.contains("join a spot"),
        "the absent-space panel must use current user-facing terminology"
    );
    assert!(
        SPACE.contains("aria-label=\"Space name\""),
        "the repository-name control must expose the current noun"
    );
}

/// The selectors of every style rule in `css`, including rules nested in
/// `@media` and `@container`; keyframe steps are not selectors.
fn style_rule_selectors(css: &str) -> Vec<String> {
    #[derive(PartialEq)]
    enum Block {
        Group,
        Keyframes,
        Rule,
    }
    let mut stack: Vec<Block> = Vec::new();
    let mut selectors = Vec::new();
    let mut head = String::new();
    let mut in_comment = false;
    let mut chars = css.chars().peekable();
    while let Some(c) = chars.next() {
        if in_comment {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_comment = false;
            }
            continue;
        }
        match c {
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                in_comment = true;
            }
            '{' => {
                let trimmed = head.trim();
                let block = if trimmed.starts_with("@keyframes") {
                    Block::Keyframes
                } else if trimmed.starts_with('@') {
                    Block::Group
                } else {
                    Block::Rule
                };
                if block == Block::Rule && stack.iter().all(|b| *b == Block::Group) {
                    selectors.extend(trimmed.split(',').map(|part| part.trim().to_owned()));
                }
                stack.push(block);
                head.clear();
            }
            '}' => {
                stack.pop();
                head.clear();
            }
            ';' => head.clear(),
            _ => head.push(c),
        }
    }
    selectors
}

#[dialog_common::test]
fn it_vendors_the_line_under_a_space_scoped_to_its_own_classes() {
    for (file, text, scope) in [
        ("in-browser/space-line.css", GOOEY_SPACE_LINE, ".tonk-path"),
        ("in-agent/in-agent.css", GOOEY_IN_AGENT, ".tonk"),
    ] {
        assert!(
            text.starts_with(&format!("/* Vendored from tonk-labs/gooey {file} at ")),
            "gooey/{file} must name the gooey revision it was copied from",
        );
        // The line sits under a space, and every guest receives these
        // sheets, so nothing in them may reach a space: every rule stays
        // inside Tonk's own classes.
        let selectors = style_rule_selectors(text);
        assert!(!selectors.is_empty(), "gooey/{file} has no rules");
        for selector in selectors {
            assert!(
                selector.starts_with(scope),
                "gooey/{file} must stay inside `{scope}`: `{selector}`",
            );
        }
    }
    // The nextest archive runs without the source tree. Embed the faces
    // alongside the stylesheet and verify the WOFF2 signature.
    macro_rules! check_face {
        ($face:literal) => {{
            let bytes = include_bytes!(concat!(
                "../../tonk-core/assets/library/gooey/in-agent/fonts/",
                $face
            ));
            assert!(GOOEY_IN_AGENT.contains(concat!("url(\"fonts/", $face, "\")")));
            assert!(bytes.starts_with(b"wOF2"), "invalid WOFF2: {}", $face);
        }};
    }
    check_face!("ibm-plex-sans-condensed-latin-400-normal.woff2");
    check_face!("ibm-plex-sans-condensed-latin-500-normal.woff2");
    check_face!("ibm-plex-sans-condensed-latin-600-normal.woff2");
    check_face!("ibm-plex-sans-latin-400-normal.woff2");
    check_face!("ibm-plex-mono-latin-400-normal.woff2");
}

#[dialog_common::test]
fn it_keeps_the_hub_on_the_shared_theme_tokens() {
    // The hub page is `.tonk-hub`: its colours, type and sizes are Tonk's
    // look, the `--tonk-*` names `gooey/tonk-look.css` sets, which the
    // vendored `gooey/in-browser/hub.css` reads. The page links both.
    for contract in [
        // Hidden until its stylesheets load, so it never flashes unstyled.
        "<div class=\"hub-page tonk-hub\" style=\"visibility:hidden\" data-styling>",
        ".hub-page[data-styling] { animation:hub-styled 0s linear 2s forwards; }",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the Hub must draw from Tonk's look: missing `{contract}`",
        );
    }
    for sheet in ["tonk-look.css", "in-browser/hub.css"] {
        let link = format!("<link rel=\"stylesheet\" href=\"/library/gooey/{sheet}\"");
        assert!(PAGE.contains(&link), "the page links {sheet}");
    }
    for (file, text) in [
        ("tonk-look.css", GOOEY_LOOK),
        ("in-browser/hub.css", GOOEY_HUB),
    ] {
        assert!(
            text.starts_with(&format!("/* Vendored from tonk-labs/gooey {file} at ")),
            "gooey/{file} must name the gooey revision it was copied from",
        );
    }
    assert!(GOOEY_LOOK.contains(".tonk-hub, .tonk-desk { color-scheme: light dark; }"));
    assert!(GOOEY_HUB.contains(".hub-line { position: sticky;"));

    // The parts of the page the mocks have not reached yet keep their
    // older palette. Colors live in ONE place — the token block at the top of the hub's
    // own `style: ui`, which travels with the view. The hub must CONSUME
    // those tokens rather than restating a color at each use; a raw hex in
    // a rule is the drift this contract exists to prevent.
    //
    // The tokens are LITERAL by design (the fabb wireframes' values), not
    // aliases over a component library's theme: that is what lets the page
    // carry its own colors instead of depending on a stylesheet the host
    // injects into every guest.
    for consumed in ["color:var(--ink)", "var(--frost-solid)", "var(--wash-p)"] {
        assert!(
            PROFILE.contains(consumed),
            "the Hub must consume the shared theme token `{consumed}`",
        );
    }
    // The literals belong to the token block and nowhere else: declared
    // once, consumed by name everywhere after.
    for declared in [
        "--page:#",
        "--ink:#",
        "--cur:#",
        "--panel:#",
        "--frost:rgba(",
    ] {
        assert!(
            PROFILE.contains(declared),
            "the Hub's token block must declare `{declared}` — the palette \
             travels with the view, not with an injected stylesheet",
        );
    }
}

#[dialog_common::test]
fn it_builds_a_responsive_hub_collection_with_a_settings_route() {
    for contract in [
        "<hub-bar class=\"hub-top\">",
        "<svg class=\"hub-logo\"",
        // Your name is a toggle: a chevron, and aria-expanded on the sheet.
        "<a class=\"hub-me account-trigger\" href=\"/account\" data-account-trigger role=\"button\"",
        "aria-expanded=\"false\" aria-controls=\"account-sheet\">",
        "<section class=\"hub-sheet\" data-spaces-sheet aria-label=\"your spaces\">",
        "<div class=\"hub-line\">",
        "<h2 class=\"hub-line-name\" tabindex=\"-1\" data-spaces-line>Spaces <span class=\"hub-count\" data-space-count></span></h2>",
        "<button class=\"hub-btn hub-btn--main\" type=\"button\" data-new-space data-space-create-open>new space</button>",
        "<hub-collection class=\"hub-rows\"",
        "<div class=\"hub-row space-card\"",
        "<button type=\"button\" class=\"hub-btn hub-toggle\" aria-label=\"Manage {name}\" aria-expanded=\"false\" aria-controls=\"body-{subject}\" disabled>",
        "<span class=\"hub-name\" title={name}>{name}</span>",
        "with=\"main@profile:tonk\"",
        "<nav class=\"mobile-nav\"",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the responsive Hub collection must contain `{contract}`",
        );
    }
    // A row is a line in the sheet now, not a card with a picture.
    for rejected in [
        "class=\"space-preview\"",
        "class=\"space-description\"",
        "<hub-collection class=\"stack",
    ] {
        assert!(
            !PROFILE.contains(rejected),
            "the Hub's rows must reject `{rejected}`",
        );
    }
    let rejected = "class=\"shead";
    assert!(
        !PROFILE.contains(rejected),
        "the responsive Hub collection must reject `{rejected}`",
    );
    // An empty list says so inside the sheet in one short, quiet line, so
    // the sheet does not end at its line (Jack's call: a list still arriving
    // after sign-in shows it for a moment). It is the display's `empty`
    // slot, so it shows only once the list has answered.
    assert!(
        PROFILE.contains("<div slot=\"empty\" class=\"hub-empty\"><p>No spaces yet.</p></div>"),
        "the empty Hub must say it has no spaces, in the sheet",
    );
    // The one place that may say so is the wall on a settings task page
    // (an app or a terminal asking for the account), where it is true.
    let drawn = view(&PROFILE, ":hub-view/ui");
    let wall = "<div class=\"fabb-page signed-out-wall\"";
    let hub = drawn.replace(between(drawn, wall, "</section>"), "");
    let hub = hub.to_lowercase();
    for rejected in ["signed out", "no spaces available"] {
        assert!(
            !hub.contains(rejected),
            "a provider-free local profile must not claim `{rejected}`",
        );
    }
    for contract in [
        // The account affordance, whatever renders it. This named
        // `<ui-hub-account>` while the bar was an element; the contract
        // is that a provider-free Hub still offers the account tab, not
        // which tag draws it.
        "<hub-bar",
        "href=\"/space/{subject}\"",
        "<space-create",
        "data-space-create-open",
        "description: form.elements.description?.value",
        ":description (option text)",
        "form=\"create-space-mobile\"",
    ] {
        assert!(
            PROFILE.contains(contract),
            "provider-free Hub access must preserve `{contract}`",
        );
    }
}

#[dialog_common::test]
fn it_deals_stable_weighted_frames_from_space_identity() {
    let collection = element(&PROFILE, "hub-collection");
    for contract in [
        "self.hash(subject)",
        "data-space-subject",
        "const stepDown = { 15: 7, 7: 3, 3: 1, 1: 1 }",
        "--fr-r-mobile",
        "attributeFilter: ['data-space-subject', 'data-space-thumbnail', 'data-sync-case', 'data-pinned', 'data-opened']",
    ] {
        assert!(
            collection.contains(contract),
            "stable weighted frames must preserve `{contract}`",
        );
    }
    for rejected in ["Math.random", "dataset.index", "childElementCount"] {
        assert!(
            !collection.contains(rejected),
            "frame identity must not depend on `{rejected}`",
        );
    }
}

#[dialog_common::test]
fn it_separates_space_management_from_opening_and_sharing() {
    assert!(!PROFILE.contains("data-space-copy-link"));
    assert!(!PROFILE.contains("People already in the space stay in."));
    for control in [
        "data-space-search",
        r#"data-section="members""#,
        r#"data-section="sharing""#,
        r#"data-section="settings""#,
        "data-member-search",
        "data-email-invite",
        "data-agent-search",
    ] {
        assert!(PROFILE.contains(control), "missing {control}");
    }
}

#[dialog_common::test]
fn it_answers_a_resend_activation_request_in_place() {
    for contract in [
        "<resend-activation><button type=\"button\" data-resend-activation>",
        "data-resend-status role=\"status\"",
        ":name/referent tonk:element/resend-activation",
        "invoke(':account/resend-activation', { at: Date.now() }",
        "the: 'xyz.tonk.resend-activation/status'",
        "result?.status === 'requested'",
        "result?.status === 'failed'",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the activation notice must show what came of a resend: `{contract}`"
        );
    }
}

#[dialog_common::test]
fn it_renames_a_space_from_the_hub_row() {
    for contract in [
        "data-space={subject}",
        "data-space-rename-open",
        // The submit dispatches under its own receipt and closes the
        // dialog only on the worker's answer for that receipt.
        "invoke(':tonk/rename-repository', { name, space: form.dataset.space }",
        "the: 'xyz.tonk.repository-rename/status'",
        "result?.status === 'renamed'",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the Hub rename path must preserve `{contract}`"
        );
    }
}

#[dialog_common::test]
fn it_aligns_the_hub_space_actions_in_one_flex_context() {
    assert!(
        css_rule(
            &PROFILE,
            "space-actions > :is(space-create, space-remove) {"
        )
        .contains("display:contents"),
        "authority-aware removal must remain in the row footer"
    );
    assert!(
        PROFILE.contains("<space-actions class=\"hub-own\" hidden>"),
        "the space controls must share the row footer"
    );
}

#[dialog_common::test]
fn it_separates_the_account_roster_into_independent_blocks() {
    let menu = css_rule(&PROFILE, ".account-menu {");
    for contract in ["display:flex", "flex-direction:column", "gap:7px"] {
        assert!(
            menu.contains(contract),
            "the account roster must contain `{contract}`",
        );
    }
    let profiles = css_rule(&PROFILE, ".account-menu__profiles {");
    assert!(
        profiles.contains("gap:7px"),
        "profiles must keep the same 7px rhythm as Hub space rows",
    );
    let row = css_rule(&PROFILE, ".account-menu__row {");
    assert!(
        row.contains("box-shadow:0 0 0 1px var(--ring)"),
        "each account row must carry its own ring",
    );
    assert!(
        !row.contains("border-bottom"),
        "separated account blocks must not retain fused row dividers",
    );
}

/// The names an element's methods and attributes are given are hyphenated,
/// never camelCase.
///
/// The runtime makes the camelCase name of a hyphenated one
/// (`link-request` becomes `self.linkRequest`). The settings panel shipped
/// with `linkRequest` once and every act on it failed with "is not a
/// function", so the spelling is pinned here.
#[dialog_common::test]
fn it_hyphenates_every_element_dictionary_key() {
    let mut named = 0;
    for library in [&*PROFILE, &*SPACE] {
        for dictionary in ["method", "attribute", "getter", "setter"] {
            let at = format!(":element/{dictionary} {{\"");
            for said in library.split(&at).skip(1) {
                let key = said.split('"').next().unwrap_or_default();
                let camel = key.contains(|c: char| c.is_ascii_uppercase());
                assert!(!camel, "the {dictionary} `{key}` is hyphenated");
                named += 1;
            }
        }
    }
    assert!(named > 0, "the elements have methods");
}

#[dialog_common::test]
fn it_serves_settings_as_a_routed_page_of_the_hub() {
    // `/settings` and `/settings/link` are real routes, reached by href
    // from the account menu or opened by a terminal asking for access,
    // and both resolve to the hub itself: one view for `/` and the
    // settings path, so moving between them is a path change the view
    // re-renders in place rather than a page swap. The bar carries the
    // path and picks the section that shows.
    for route in ["/settings", "/settings/link"] {
        let definition = between(&PROFILE, &format!(":route/path \"{route}\""), ")");
        assert!(
            definition == " :route/concept :xyz.tonk/hub",
            "{route} resolves to the hub, not a page of its own",
        );
    }
    assert!(PROFILE.contains("<hub-bar class=\"hub-top\">"));
    assert!(!PROFILE.contains("tab=\"account\">"));
    assert!(!PROFILE.contains(".hub-settings"));
    assert!(PROFILE.contains("href=\"/settings\""));

    // The panel is markup on the branch under an `element!:` that does
    // only what a view cannot; the Rust element is gone.
    let panel = PROFILE
        .split("<account-settings>")
        .nth(1)
        .and_then(|rest| rest.split("</account-settings>").next())
        .expect("the settings panel markup");
    assert!(PROFILE.contains(":name/referent tonk:element/account-settings"));
    assert!(!PROFILE.contains("<ui-account-settings"));
    // Two panes, the account and a terminal's request; device revocation
    // is no longer a pane.
    assert!(panel.contains("data-pane=\"account\""));
    assert!(!panel.contains("data-pane=\"devices\""));
    assert!(panel.contains("data-pane=\"link\""));
    // The acts are commands the click asserts, not fetches an element
    // makes: nothing here names an `/api/` path.
    assert!(panel.contains(":tonk/sign-out!"));
    assert!(PROFILE.contains(":tonk/add-passkey!"));
    assert!(panel.contains(":tonk/authorize-device!"));
    assert!(!panel.contains("/api/"));
    // The account is a sheet: Tonk's line with `close`, then its sections,
    // each with its action on the heading line. What can't be undone asks
    // first, in place.
    for contract in [
        "<section class=\"hub-sheet\" id=\"account-sheet\" data-account-sheet aria-label=\"account settings\">",
        // The sheet's sections sit in the hub's 16px gutter.
        "<div class=\"hub-account\">",
        // A change that didn't land says so in the line, with try again.
        "<button class=\"hub-btn\" type=\"button\" data-account-retry hidden>try again</button>",
        "<h2 class=\"hub-line-name\" tabindex=\"-1\" data-account-line>account settings</h2>",
        "<a class=\"hub-btn\" href=\"/\" data-return-spaces data-account-close>close</a>",
        "<h3 id=\"sec-conn\">Tools connected by link</h3>",
        r#"data-account-tab="agents" aria-pressed="false">Connected agents</button>"#,
        "<h3 id=\"sec-device\">this device</h3><button class=\"hub-btn\" type=\"button\" data-sign-out-open>sign out on this device</button>",
        "<p>Sign out on this device? Your spaces stay in your account.</p>",
        "<button class=\"hub-btn\" type=\"button\" data-ask-keep>stay signed in</button><button class=\"hub-btn hub-btn--ring\" type=\"button\" data-sign-out-submit onclick=\"{:assert (:tonk/sign-out! ",
        "data-agent-connections hidden",
        // Connections load on opening; there is no refresh button, and
        // with none the note says how one connects.
        "data-connections-note",
        r#"<tonk-display model=":xyz.tonk.account/registered" view="deletion">"#,
    ] {
        assert!(
            panel.contains(contract),
            "the account sheet must carry `{contract}`"
        );
    }
    assert!(!panel.contains("data-sign-out-dialog"));
    assert!(!panel.contains("data-connections-refresh"));
    assert!(!panel.contains("remove this device"));
    assert!(!panel.contains("confirm device removal"));
    assert!(PROFILE.contains("data-add-passkey"));
    assert!(!panel.contains("switch-panel"));
    assert!(!panel.contains("data-add-profile"));
    assert_eq!(panel.matches("href=\"/settings\"").count(), 0);
    // The name, address and passkeys are facts, so the panel mounts the
    // view that renders them rather than carrying their markup; the
    // ceremony's progress is a row it words.
    assert!(
        panel.contains(r#"<tonk-display model=":xyz.tonk.account/registered" view="settings">"#),
        "the account pane must render the registration facts, not paint them",
    );
    assert!(panel.contains(
        r#"<tonk-display model=":xyz.tonk.ceremony/status" entity="state:ceremony" view="settings">"#
    ));

    // Deleting stands apart, on the registration view, because the
    // command carries the verified address and that view has it. It asks
    // first in place; the answer is `delete with passkey`.
    let deletion = view(&PROFILE, ":account-registered-view/deletion");
    assert!(deletion.contains("data-delete-account-submit data-email={email}"));
    assert!(deletion.contains(":tonk/delete-account! "));
    assert!(deletion.contains("<p>Delete your account? This can’t be undone.</p>"));
    assert!(deletion.contains("data-ask-keep>keep account</button>"));
    assert!(deletion.contains("<span data-delete-submit-label>delete with passkey</span>"));
    assert!(
        deletion.contains(r#"<tonk-display model=":xyz.tonk.space/owned" view="deletion">"#),
        "what the deletion deletes is counted from the owned-space facts",
    );
    assert!(!deletion.contains("data-delete-confirm"));
    // The name saves when you leave the field: no save button.
    let name_form = PROFILE
        .split("<form class=\"hub-kv\" data-profile-rename-form")
        .nth(1)
        .and_then(|rest| rest.split("</form>").next())
        .expect("the display-name form");
    assert!(
        !name_form.contains("onsubmit"),
        "the receipt-aware submit handler must own dispatch",
    );
    for contract in [
        "name=\"name\" type=\"text\"",
        "maxlength=\"50\" autocomplete=\"name\"",
    ] {
        assert!(
            name_form.contains(contract),
            "the display-name form must preserve `{contract}`",
        );
    }
    assert!(!name_form.contains("save changes"));
    assert!(PROFILE.contains("if (error) error.textContent = 'Your name can’t be empty.';"));
    assert!(PROFILE.contains("self.receipt(['changed your name to', name]);"));
    assert!(
        PROFILE.contains("'This is your only passkey. Add another for a second way to sign in.'")
    );
}

#[dialog_common::test]
fn it_keeps_machine_instructions_in_the_production_copy_prompt() {
    let library = &*SPACE;
    let copied = library
        .split("copy-label=\"copy prompt\"")
        .nth(1)
        .and_then(|tail| tail.split("</wa-copy-button>").next())
        .expect("the agent prompt copy button");
    let command = "npx --yes @tonk/cli join '{link}'";
    assert_eq!(
        copied.matches(command).count(),
        1,
        "the clipboard prompt must carry one production CLI command",
    );
    assert!(
        !library
            .split("copy-label=\"copy prompt\"")
            .next()
            .unwrap_or_default()
            .contains(command),
        "machine instructions must not be visible before the copy button",
    );
    assert!(
        copied.contains("Only report connected after it prints \"Agent connection confirmed\""),
        "the clipboard prompt must define the success boundary",
    );
    assert!(
        copied.contains("npx --yes @tonk/cli --space NAME join"),
        "the resume command must work without a globally installed CLI",
    );
    assert!(
        copied.contains("If access expires or is revoked, ask me for a fresh link."),
        "the prompt must request fresh authority after expiry or revocation",
    );
    assert!(
        library.contains("join --via ${JSON.stringify(page.origin)}"),
        "non-production prompts must select the exact issuing deployment",
    );
    assert!(
        library.contains("page = new URL(this.getAttribute(\"link\"))"),
        "sandboxed space views must derive loopback from the invitation origin",
    );
    assert!(
        library.contains("const executable = local ? \"tonk\" : \"npx --yes @tonk/cli\""),
        "loopback prompts must use the locally built CLI",
    );
}

#[test]
fn it_keeps_ready_agent_invites_to_one_primary_action() {
    let library = &*SPACE;
    let ready = library
        .split("<div data-agent-mode=\"scoped\" hidden>")
        .nth(1)
        .and_then(|tail| tail.split("</agent-prompt>").next())
        .expect("the ready agent prompt");
    assert!(ready.contains("class=\"agent-prompt__copy\""));
    assert!(
        !ready.contains("<button"),
        "a ready reusable invite needs no competing regeneration action",
    );
    assert!(!ready.contains("creating a new invite"));
    assert!(
        library.contains("data-invite-action=\"new\""),
        "lost and historical invitations must retain their recovery action",
    );
}

#[dialog_common::test]
fn agent_consent_uses_the_task_sheet_for_both_steps() {
    let sheet = PROFILE
        .split_once("data-pane=\"agent\" hidden data-agent-approval")
        .expect("agent approval pane")
        .1
        .split_once("</section>")
        .expect("end of the task sheet")
        .0;
    for part in [
        "class=\"fabb-task-step\" data-agent-counter",
        "<dl class=\"fabb-ledger\">",
        "<dt>your account</dt>",
        "<fieldset class=\"fabb-group\" data-agent-options",
        "<ul class=\"fabb-reach\" data-agent-spaces",
        "class=\"fabb-actions\" data-agent-panel=\"agent\"",
        "class=\"fabb-request\" data-agent-panel=\"spaces\"",
        "class=\"fabb-request\" data-agent-panel=\"working\"",
        "class=\"fabb-actions\" data-agent-actions hidden",
        "data-agent-approve>connect agent</button>",
    ] {
        assert!(
            sheet.contains(part),
            "missing consent sheet component {part}"
        );
    }
}

#[dialog_common::test]
fn it_renders_join_refusals_as_neutral_edge_walls() {
    let failure = view(&PROFILE, ":join-failure-view/ui");
    let route = view(&PROFILE, ":join-route-view/ui");

    for rejected in ["<wa-callout", "variant=\"danger\""] {
        assert!(
            !failure.contains(rejected),
            "the closed-invitation wall must not expose `{rejected}`",
        );
    }
    // Any other failure says its own reason, one of the worker's fixed
    // sentences, and not that somebody turned the link off.
    let other = failure.split("data-link-failed").nth(1).unwrap_or_default();
    assert!(other.contains("{reason}"), "{failure}");
    for rule in [
        ".join-closed:not([data-kind=\"revoked\"]) [data-link-closed]",
        ".join-closed:not([data-kind=\"outdated\"]) [data-link-outdated]",
        ".join-closed:is([data-kind=\"expired\"], [data-kind=\"revoked\"], [data-kind=\"outdated\"]) [data-link-failed]",
    ] {
        assert!(PROFILE.contains(rule), "{rule}");
    }
    // The mock's #link-off: a revoked link reads as turned off, not
    // expired. The worker can also report a confirmed expiry.
    assert!(failure.contains("heading=\"this passlink was turned off\""));
    assert!(failure.contains("so it can’t be used to join. Ask them for a new one."));
    assert!(failure.contains("heading=\"this passlink expired\""));
    assert!(failure.contains("data-kind={kind}"));
    // A wall is never a dead end for someone signed in (PAGES.md).
    assert!(failure.contains("<a href=\"/\">your spaces</a>"));
    assert!(!failure.contains("edge-field edge-field--settled"));
    assert!(!failure.contains("paste a new link"));
    assert!(!failure.contains("tonk-join-retry"));
    assert!(!failure.contains("join this space"));
    assert!(!failure.contains("start a new space"));
    // The only form is the bare /join page's paste field, which joins
    // through the same command the page's own location does; the
    // failure wall above stays a closed wall with no field of its own.
    assert_eq!(route.matches("<form").count(), 1);
    assert_eq!(route.matches("<input").count(), 1);
    let paste = route
        .split("<join-paste")
        .nth(1)
        .and_then(|tail| tail.split("</join-paste>").next())
        .expect("the paste form lives in <join-paste>");
    assert!(paste.contains("<form") && paste.contains("<input"));
    assert!(route.contains("<join-paste class=\"join-paste\" onmount=(:tonk/join! "));
    assert!(
        PROFILE
            .contains(".join-view:not([data-path=\"/join\"]) .join-paste-task { display:none; }")
    );
    assert!(!route.contains("tonk-invite-link"));
    assert!(route.contains("<page-mount onmount=(:tonk/join! "));
    assert_eq!(failure.matches("class=\"fabb-actions\"").count(), 1);
}

#[dialog_common::test]
fn it_keeps_join_failure_chrome_and_actions_visually_consistent() {
    let route = view(&PROFILE, ":join-route-view/ui");

    // A task page (gooey in-browser/PAGES.md): the vendored parts draw
    // it, so the view sets no colour, size or font of its own.
    assert!(route.contains("<main class=\"join-view fabb-page\""));
    assert!(route.contains("<section class=\"fabb-task join-paste-task\""));
    assert!(!route.contains("--edge-"), "no tokens of the view's own");
    // The top is the logotype alone: a task page has no navigation
    // (PAGES.md), so the mark is not a link home.
    assert!(route.contains("<header class=\"fabb-top\"><svg class=\"fabb-logo\""));
    assert!(
        !PROFILE.contains("<header class=\"fabb-top\"><a"),
        "no task page's logotype is a link",
    );
    assert!(
        PROFILE.contains(".join-status:has(.join-closed) .join-opening { display:none; }"),
        "retained failure content must suppress the opening row even while its display reconnects",
    );

    let opening = css_rule(&PROFILE, ".join-opening {");
    for contract in [
        "position:fixed",
        "inset:0",
        "align-items:center",
        "justify-content:center",
        "background:var(--tonk-ground)",
    ] {
        assert!(
            opening.contains(contract),
            "the pending join must match the centred boot pulse with `{contract}`",
        );
    }
    assert!(PROFILE.contains("class=\"join-opening-status\""));
    assert!(PROFILE.contains("class=\"tonk-pulse\""));
    assert!(PROFILE.contains(
        ".join-view:not([data-path=\"/join\"]):has(.join-status-slot[data-state=\"ready\"]):not(:has(.join-closed))"
    ));

    // The answers are the hub's buttons, at the right edge.
    assert!(route.contains("<div class=\"fabb-actions\"><a href=\"/\">your spaces</a><button type=\"submit\" form=\"join-paste-form\">join</button></div>"));
}

#[dialog_common::test]
fn it_sizes_the_join_route_to_the_dynamic_mobile_viewport() {
    let route = view(&PROFILE, ":join-route-view/ui");
    // The join route is a task page: gooey's sheet sizes it, the legacy
    // viewport first and the dynamic one after it.
    assert!(route.contains("class=\"join-view fabb-page\""));
    let page = css_rule(TASK_PAGES_CSS, ".fabb-page {");
    let fallback = page
        .find("min-height: 100vh")
        .expect("legacy viewport fallback");
    let dynamic = page
        .find("min-height: 100dvh")
        .expect("dynamic mobile viewport");
    assert!(
        fallback < dynamic,
        "the dynamic viewport declaration must follow and override the fallback"
    );
}

#[dialog_common::test]
fn it_declares_mobile_target_and_input_floors_for_hub_and_join() {
    for contract in [
        ".mobile-nav > a, .mobile-nav > space-create { min-width:0; min-height:54px; }",
        ".mobile-nav > a, .mobile-nav .mobile-create { display:flex; width:100%; min-height:54px;",
        ".account-menu__row { min-height:44px; }",
    ] {
        assert!(
            PROFILE.contains(contract),
            "mobile Hub CSS must contain `{contract}`"
        );
    }
    // The join route's answers are a task page's buttons: 44px to see on a
    // touch screen.
    assert!(
        TASK_FORMS_CSS
            .contains("@media (pointer:coarse){.fabb-actions :is(button,a){min-height:44px}")
    );
}

#[test]
fn it_offers_only_scoped_agent_prompts_without_account_approval() {
    let library = &*SPACE;
    assert!(library.contains("/^#tonk-agent-v[12]=/.test(hash)"));
    assert!(!library.contains("data-agent-mode=\"legacy\""));
    assert!(!library.contains("--switch-account"));
    let unsupported = library
        .split("<div data-agent-mode=\"unsupported\" hidden>")
        .nth(1)
        .unwrap()
        .split("<div data-agent-mode=\"scoped\" hidden>")
        .next()
        .unwrap();
    assert!(!unsupported.contains("wa-copy-button"));
    assert!(unsupported.contains("tonk join"));
    assert!(!unsupported.contains("tonk link"));
    assert!(library.contains(":tonk/new-agent-invite!"));
    assert!(library.contains("(concept :tonk/new-agent-invite "));

    let scoped = library
        .split("<div data-agent-mode=\"scoped\" hidden>")
        .nth(1)
        .and_then(|tail| tail.split("</wa-copy-button>").next())
        .expect("separate scoped prompt, hidden until its envelope is selected");
    assert_eq!(
        scoped.matches("npx --yes @tonk/cli join '{link}'").count(),
        1
    );
    assert!(scoped.contains("npx --yes @tonk/cli --space NAME join"));
    assert!(
        scoped.contains("Only report connected after it prints \"Agent connection confirmed\"")
    );
    assert!(scoped.contains("acknowledged receipt push"));
    assert!(scoped.contains("Multiple holders of this link share the same invitation authority"));
    assert!(scoped.contains("ask me for a fresh link"));
    assert!(!scoped.contains("join --agent"));
    assert!(!scoped.contains("--switch-account"));
    assert!(!scoped.contains("requires account {account}"));
}

#[test]
fn it_renders_all_grant_set_receipts_without_claiming_agent_presence() {
    let receipt = view(&SPACE, ":agent-connection-view/ui");
    let listed = view(&SPACE, ":agent-connection-view/directory");
    assert!(listed.contains("{receipt}"));
    assert!(receipt.contains("agent setup confirmed"));
    assert!(receipt.contains("not whether the agent is online"));
    assert!(receipt.contains("data-this={this}"));
    assert!(!receipt.contains("position: fixed"));
    assert!(!receipt.contains("role=\"status\""));
    let shell = view(&SPACE, ":workspace-shell-view/ui");
    assert!(
        !shell.contains("tonk:agent-connection"),
        "opening a space must not render shared receipts as notifications"
    );
    assert!(!receipt.contains("Your agent connected"));
    assert!(!SPACE.contains("entity=\"id:tonk:agent-connection\" model=tonk:agent-connection"));
}

/// `/seed/<url>` offers the New-space dialog with the URL carried as the
/// `seed` of the `space/create` it submits, and says where the definitions
/// come from before anything is created.
#[dialog_common::test]
fn it_offers_to_create_a_space_from_the_url_in_a_seed_link() {
    assert!(
        PROFILE.contains(r#":route/path "/seed/{*url}""#),
        "the profile must route /seed/<url>"
    );
    let view = view(&PROFILE, ":seed-route-view/ui");
    assert!(
        view.contains(r#"<input type="hidden" name="seed" value={url}>"#),
        "the dialog's form must carry the captured URL as its seed"
    );
    assert!(
        view.contains("<space-create autoopen>"),
        "the seed page must open its dialog on arrival"
    );
    assert!(
        view.contains("continue only if you trust where they come from"),
        "the dialog must warn that the definitions come from elsewhere"
    );
    assert!(
        PROFILE.contains("record.seed = seed;") && PROFILE.contains(":seed (option text)"),
        "<space-create> must forward a form's seed to space/create"
    );
}

/// A real seed link reaches the seed route, not the profile's catch-all,
/// with the source URL captured whole: its `//` and its own path intact.
#[dialog_common::test]
fn it_routes_a_seed_link_to_the_seed_page_with_the_url_intact() {
    let mut router = tonk_router::Router::new();
    for path in PROFILE.split(":route/path \"").skip(1) {
        let path = path.split('"').next().unwrap_or_default();
        if let Ok(route) = tonk_router::Route::parse_pattern(path) {
            router.insert(route, path.to_owned());
        }
    }
    let matched = router
        .recognize("/seed/https://tonk.network/library/notebook.clj")
        .expect("a seed link matches a route");
    assert_eq!(matched.value, "/seed/{*url}");
    assert_eq!(
        matched.params.get("url"),
        Some("https://tonk.network/library/notebook.clj")
    );
}

/// A hub row draws the space's sync disc, derived on the profile branch
/// from facts this device holds: the space's upstream and this device's
/// pause preference. It shows no role or people count, since the profile
/// branch records neither and the hub shows only recorded facts.
#[dialog_common::test]
fn it_derives_each_hub_rows_sync_disc_and_no_unrecorded_role() {
    for contract in [
        "(concept :space/sync ",
        "(concept :replica/sync-enabled ",
        ":the xyz.tonk.space/sync",
        ":the xyz.tonk.sync/enabled",
        "<span class=\"hub-disc\" role=\"img\" data-sync-case={sync}></span>",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the hub row must carry `{contract}`",
        );
    }
    for absent in [
        "(concept :space/role ",
        "data-role-case",
        "class=\"hub-role\"",
    ] {
        assert!(
            !PROFILE.contains(absent),
            "the hub row must not infer `{absent}`",
        );
    }
    // The cases rank: a paused space that has an upstream reads as paused,
    // and one nothing better speaks for reads as local.
    let rank = |case: &str| {
        let ranked = between(
            &PROFILE,
            "(deduce (?this :space/sync-case*",
            &format!(":case case:{case}"),
        );
        ranked
            .rsplit(":rank ")
            .next()
            .unwrap_or_default()
            .trim()
            .parse::<u8>()
    };
    let [paused, synced, local] = ["paused", "synced", "local"].map(|case| rank(case).unwrap());
    assert!(
        paused < synced && synced < local,
        "paused, then synced, then local"
    );
}

/// A hub row unfolds its details in place; the separate open link requests
/// a new tab. Closed details stay in the page, inert and out of the tab order.
#[dialog_common::test]
fn it_unfolds_a_hub_row_and_opens_its_space_separately() {
    for contract in [
        "<button type=\"button\" class=\"hub-btn hub-toggle\" aria-label=\"Manage {name}\" aria-expanded=\"false\" aria-controls=\"body-{subject}\" disabled>",
        "<a class=\"hub-open hub-launch\" href=\"/space/{subject}\" target=\"_blank\" rel=\"noopener\"",
        "opens in a new tab",
        "<div class=\"hub-body\" id=\"body-{subject}\" inert>",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the hub row must carry `{contract}`",
        );
    }
    // The panel has a named open link, without repeating the raw address.
    assert!(!PROFILE.contains("data-space-address"));
    let collection = element(&PROFILE, "hub-collection");
    for contract in [
        // one row open at a time
        "if (other !== row) self.fold(other, false);",
        // closed details leave the tab order
        "if (body) body.inert = !open;",
        // Escape folds the open row and hands focus back to its button
        "row.querySelector('.hub-toggle')?.focus();",
        // a keyboard press lands at once
        "page.setAttribute('data-still', '');",
    ] {
        assert!(
            collection.contains(contract),
            "the hub collection must keep `{contract}`",
        );
    }
}

/// While the spaces list loads, placeholder rows hold its place past
/// 400ms and Tonk's line says `loading`; when the service worker cannot
/// be reached before any row shows, the sheet says so with `try again`.
#[dialog_common::test]
fn it_shows_loading_rows_and_a_didnt_load_sheet_for_the_spaces_list() {
    for contract in [
        "<ul slot=\"loading\" class=\"hub-wait\" aria-hidden=\"true\">",
        "<div class=\"hub-skel\"><i></i><i></i></div>",
        ".hub-wait { list-style:none; margin:0; padding:0; animation:hub-wait-in 400ms step-end; }",
        "<div slot=\"offline\" class=\"hub-empty hub-failed\"><p>Your spaces didn’t load. Check your connection and try again.</p><button class=\"hub-btn hub-btn--main\" type=\"button\" data-spaces-retry>try again</button></div>",
        "tonk-display:has(.space-card) > .hub-failed { display:none; }",
        "count.textContent = list === 'loading' ? 'loading' : list === 'ready' ? '0' : '';",
        "button.disabled = list === 'loading';",
        "if (event.target?.closest?.('[data-spaces-retry]')) { self.listRetry(); return; }",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the spaces sheet must carry `{contract}`",
        );
    }
    assert_eq!(
        PROFILE
            .matches("<li class=\"hub-wait-row\"><div class=\"hub-skel\">")
            .count(),
        5,
        "five placeholder rows",
    );
}

/// A rename or a removal in the hub leaves a receipt in the spaces line,
/// below its controls, and announces it. The hub follows the command to
/// its outcome, since a removed space's row leaves before `removed`.
#[dialog_common::test]
fn it_gives_a_receipt_in_the_spaces_line_after_a_change() {
    for contract in [
        "<span class=\"hub-receipt\" tabindex=\"-1\" data-hub-receipt hidden></span>",
        "<button class=\"hub-btn\" type=\"button\" data-hub-undo data-wait=\"undoing\" hidden>undo</button>",
        "<div class=\"hub-sr\" role=\"status\" aria-live=\"polite\" data-hub-live></div>",
        "slot.replaceChildren(...parts);",
        "<div class=\"hub-line-l hub-result\"><span class=\"hub-receipt\"",
        "self.fail('Couldn’t undo that, so the change stays.', pending.run, 'undoing');",
        "self.closest('hub-discover')?.follow?.(id, 'repository-rename', 'renamed',",
        "self.closest('hub-discover')?.follow?.(id, 'space-removal', 'removed',",
        "[action === 'leave' ? 'left' : 'deleted', name]",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the spaces line must carry `{contract}`",
        );
    }
}

/// An open hub row lists the space's links from what the worker records,
/// using the designated default flag to distinguish reset from removal.
#[dialog_common::test]
fn it_lists_a_spaces_links_in_its_open_hub_row() {
    for contract in [
        ":name/referent tonk:element/space-links",
        "<space-links data-space={subject} data-name={name} hidden></space-links>",
        "self.api(`${base}/invites`)",
        "member: field('xyz.tonk.membership/member', 'Entity'),",
        "self.api('/api/account/connections')",
        // The service identifies the default independently of list order.
        "default: invite.isDefault === true",
        "/invites/${encodeURIComponent(target)}/revoke",
        "/api/account/connections/${encodeURIComponent(target)}/revoke",
        "'keep the link', 'reset passlink', true]",
        "new ClipboardItem({ 'text/plain': pending.then(",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the hub row's links must carry `{contract}`",
        );
    }
}

/// `new space` opens a row under the spaces line: a name, `make space` and
/// `not now`. An empty name and a name you already have are said under the
/// field; the hub stays, and the new space's row expands and receives focus.
#[dialog_common::test]
fn it_makes_a_new_space_from_an_inline_row_under_the_line() {
    for contract in [
        "<space-create data-inline>",
        "<form class=\"hub-new\" data-space-create-form novalidate hidden>",
        "<label for=\"new-space-name\">name</label>",
        "<input type=\"hidden\" name=\"open\" value=\"false\">",
        "<button class=\"hub-btn\" type=\"button\" data-space-create-cancel>not now</button>",
        "data-space-create-submit data-wait=\"Creating…\">make space</button>",
        "(inline ? 'Give the space a name.' : 'Enter a name for this space.')",
        ": `You already have a space called ${name.value}.`;",
        // `make space` keeps focus and says `Creating…` immediately.
        ".map((control) => hub?.waiting?.(control, self.hasAttribute('data-space-duplicate') ? 'duplicating' : 'Creating…', 0) ?? (() => {}));",
        // An error clears as the name is typed.
        "if (error?.textContent) error.textContent = '';",
        "self.made(result.detail);",
        "<personal-link hidden></personal-link>",
        "row.querySelector('.hub-toggle')?.focus({ preventScroll: true });",
    ] {
        assert!(
            PROFILE.contains(contract),
            "the inline new space row must carry `{contract}`",
        );
    }
}

#[dialog_common::test]
fn it_draws_a_missing_page_as_a_wall() {
    let view = view(&PROFILE, ":not-found-view/ui");
    // gooey in-browser/task-page.html#notfound: a whole-page status on a
    // task sheet, no disc, and `your spaces`. No Web Awesome, no tokens.
    assert!(view.contains("<main class=\"fabb-page nf\""));
    assert!(view.contains(">no page here</h1>"));
    assert!(view.contains(
        "<tonk-message kind=\"status\">There’s nothing at this address. Check the link, or ask whoever sent it.</tonk-message>"
    ));
    assert!(view.contains("<div class=\"fabb-actions\"><a href=\"/\">your spaces</a></div>"));
    for gone in ["<wa-button", "--wa-", "fabb-disc", "404"] {
        assert!(!view.contains(gone), "the wall must not draw `{gone}`");
    }
}

#[dialog_common::test]
fn it_shows_a_signed_out_wall_on_settings_task_pages() {
    // gooey in-browser/task-page.html#signed-out, on /settings/* only: a
    // wall whose sign in raises the account ceremony, in place of raising
    // it unasked. The account page and ?via keep raising theirs.
    assert!(PROFILE.contains(
        "const signedOut = path.startsWith('/settings/') && self.unlinked()\n    && !self.viaRequest() && !self.viaAsk();"
    ));
    assert!(
        PROFILE.contains("if (account && self.unlinked() && !self.viaRequest() && !signedOut) {")
    );
    assert!(PROFILE.contains("<div class=\"fabb-page signed-out-wall\" data-signed-out-wall>"));
    assert!(PROFILE.contains(">you’re signed out</h1>"));
    assert!(
        PROFILE
            .contains("<tonk-message kind=\"status\">Sign in to see your spaces.</tonk-message>")
    );
    assert!(PROFILE.contains(
        "} else if (hit('[data-signed-out-sign-in]')) {\n      self.link('needs-account');"
    ));
}

#[dialog_common::test]
fn it_draws_a_devices_request_as_the_connect_a_device_task() {
    // gooey in-browser/task-page.html #device, #device-connected,
    // #device-denied, #device-expired, #device-cancelled, #device-failed.
    let pane = PROFILE
        .split("<div class=\"pane fabb-page\" data-pane=\"link\" hidden data-link-approval>")
        .nth(1)
        .and_then(|tail| {
            tail.split("<div class=\"pane fabb-page\" data-pane=\"local-link\"")
                .next()
        })
        .expect("the device task");
    assert!(pane.contains(">connect a device</h1>"));
    assert!(pane.contains("<dt>device</dt><dd data-link-name></dd>"));
    assert!(pane.contains("<dt>your account</dt>"));
    // the account reads by its name (the mock's "Alex"), the email only
    // while no name row has arrived
    assert!(pane.contains(
        "<dd data-link-account-cell><tonk-display model=\":xyz.tonk.account/link\" view=\"label\">"
    ));
    assert!(PROFILE.contains(
        "account-settings :is([data-link-account-cell], [data-agent-account-cell]):has([data-account-name]) [data-link-account-email] { display:none; }"
    ));
    // the connected step names the device it connected
    assert!(pane.contains(
        "<span data-link-connected-name>The device</span> can now use your account. You can close this page."
    ));
    assert!(
        PROFILE.contains("self.text('[data-link-connected-name]', request.name || 'The device');")
    );
    // the safe answer first, the main one last, naming how much it grants
    assert!(pane.contains(
        "<button type=\"button\" data-link-decline>don’t allow</button><button type=\"button\" data-link-approve"
    ));
    assert!(pane.contains("data-wait=\"connecting\">allow whole account</button>"));
    for step in ["ask", "connected", "denied", "expired"] {
        assert!(
            pane.contains(&format!("data-link-step=\"{step}\"")),
            "{step}"
        );
    }
    // the terminal's answer comes back as ?link=ok|denied|invalid
    assert!(PROFILE.contains(
        "return { ok: 'connected', denied: 'denied', invalid: 'denied' }[outcome] ?? null;"
    ));
    // a cancelled or failed passkey is the same step, the reason in the form
    assert!(PROFILE.contains(
        "if (state === 'refused') self.linkError('The passkey prompt was cancelled. Try again when you’re ready.');"
    ));
    // a failure says what stayed, in the mock's words, without the
    // worker's detail
    assert!(PROFILE.contains(
        "self.linkError('Tonk couldn’t reach the device, so nothing was connected. Check that it’s still waiting, then try again.');"
    ));
    // except a handoff for another account, whose detail names both
    assert!(PROFILE.contains(
        "else if (state === 'failed' && /requires account/.test(detail)) self.linkError(`Tonk couldn’t finish, so nothing was connected."
    ));
    // the other two panes keep their copy on the same parts
    assert!(PROFILE.contains(">attach a local space to this account</h1>"));
    assert!(PROFILE.contains(">sign in through another tonk</h1>"));
}

/// What an element's script asks for that no view of the library writes: an
/// option for another page to use, or what something outside the library
/// says on it.
const OFFERED: &[(&str, &[&str])] = &[
    // Written by the sync status it holds (`tonk-fab`, `sync_status.rs`).
    ("space-line", &["data-sync-status", "state"]),
    // For whoever draws one: no view of the library sets these.
    (
        "code-editor",
        &[
            "active-line",
            "auto-focus",
            "line-numbers",
            "placeholder",
            "readonly",
        ],
    ),
    ("hub-menu", &["id"]),
    (
        "prose-editor",
        &["caret", "content", "readonly", "switcher", "value"],
    ),
];

/// The attributes `node` writes on each element of its markup, by tag.
fn written(node: &Syntax, into: &mut BTreeMap<String, BTreeSet<String>>) {
    match node {
        Syntax::Application(operator, operand) => {
            written(operator, into);
            let parts = operand.items.iter().chain(operand.terms.values());
            parts.for_each(|part| written(part, into));
        }
        Syntax::Tuple(items) => {
            if let [tag, Syntax::Map(attributes), ..] = &items[..]
                && let Some(tag) = tag.as_label()
            {
                let names = attributes.iter().map(|(name, _)| name.to_string());
                let names = names.map(|name| name.trim_start_matches(':').to_owned());
                into.entry(tag.to_owned()).or_default().extend(names);
            }
            items.iter().for_each(|item| written(item, into));
        }
        Syntax::Map(members) => members.iter().for_each(|(_, value)| written(value, into)),
        _ => {}
    }
}

/// The names `script` gives to `call`, `self.getAttribute(`, as texts.
fn named(script: &str, call: &str) -> impl Iterator<Item = String> {
    script.split(call).skip(1).filter_map(|rest| {
        let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        rest[1..].split(quote).next().map(str::to_owned)
    })
}

/// The attributes `script` reaches as members of `data`, `self.dataset.`.
fn data<'a>(script: &'a str, data: &str) -> impl Iterator<Item = (String, &'a str)> {
    script.split(data).skip(1).map(|rest| {
        let end = rest.find(|c: char| !c.is_alphanumeric());
        let (member, rest) = rest.split_at(end.unwrap_or(rest.len()));
        let mut name = "data-".to_owned();
        for letter in member.chars() {
            if letter.is_uppercase() {
                name.push('-');
            }
            name.extend(letter.to_lowercase());
        }
        (name, rest)
    })
}

/// A script that asks its element for an attribute the views write under
/// another name finds nothing and says nothing: the palette lost every
/// command of the profile that way.
#[dialog_common::test]
fn it_writes_each_attribute_an_element_reads() {
    let documents: Vec<_> = tonk_library::files()
        .filter(|(path, _)| path.ends_with(".clj"))
        .flat_map(|(_, text)| parse_document(text).trees)
        .collect();
    let mut known = BTreeMap::new();
    for form in &documents {
        written(form, &mut known);
    }
    // What a script writes, on whatever element.
    let mut set = BTreeSet::new();
    for (_, script) in tonk_library::files().filter(|(path, _)| path.ends_with(".js")) {
        set.extend(named(script, ".setAttribute("));
        set.extend(named(script, ".toggleAttribute("));
        let assigned = data(script, ".dataset.");
        let assigned = assigned.filter(|(_, rest)| {
            let rest = rest.trim_start();
            rest.starts_with('=') && !rest.starts_with("==")
        });
        set.extend(assigned.map(|(name, _)| name));
    }
    let mut scripts = Vec::new();
    for form in &documents {
        let Syntax::Application(_, asserted) = form else {
            continue;
        };
        let Some(Syntax::Application(of, facts)) = asserted.items.first() else {
            continue;
        };
        let of = of.to_string();
        let Some(tag) = of.strip_prefix("tonk:element/") else {
            continue;
        };
        for pair in facts.items.as_chunks::<2>().0 {
            let Syntax::Map(members) = &pair[1] else {
                continue;
            };
            for (name, value) in members {
                let texts = (name, value);
                let (Syntax::Constant(Value::String(name)), Syntax::Constant(Value::String(text))) =
                    texts
                else {
                    continue;
                };
                match pair[0].as_label() {
                    // What it starts with, where a view writes none.
                    Some("element/attribute") => {
                        let known: &mut BTreeSet<String> = known.entry(tag.to_owned()).or_default();
                        known.insert(name.clone());
                    }
                    Some("element/method") => scripts.push((tag.to_owned(), text.as_str())),
                    _ => {}
                }
            }
        }
    }
    let mut unwritten = Vec::new();
    let mut asked = 0;
    for (tag, method) in &scripts {
        let script = match method.strip_prefix("@include ./") {
            Some(path) => file(path),
            None => method,
        };
        let names = named(script, "self.getAttribute(")
            .chain(named(script, "self.hasAttribute("))
            .chain(data(script, "self.dataset.").map(|(name, _)| name));
        let offered = OFFERED.iter().filter(|(of, _)| of == tag);
        let offered: Vec<&str> = offered
            .flat_map(|(_, names)| names.iter().copied())
            .collect();
        for name in names {
            asked += 1;
            let there = known.get(tag).is_some_and(|known| known.contains(&name));
            if !there && !set.contains(&name) && !offered.contains(&&*name) {
                unwritten.push(format!("<{tag}> reads {name}: {method}"));
            }
        }
    }
    assert!(asked > 40, "{asked} reads found");
    assert!(unwritten.is_empty(), "{}", unwritten.join("\n"));
}
