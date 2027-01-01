//! Where the standard library lives, and the text of its documents.
//!
//! In a browser the service worker reads the library from its own origin
//! (`/library/core.clj`). Natively and in the hosted writer there is no
//! origin, so the copies compiled into `tonk-library` are read. Reading the
//! source tree instead would work on a developer's machine and nowhere else:
//! CI runs native suites from a test archive that does not carry it.
//!
//! A library is one text however many files it is in: what a space starts
//! from is [`tonk_library::SPACE`], and what a profile starts from is
//! [`tonk_library::PROFILE`]. What the files include (`"@include
//! ./table/connected.js"`) is put in here, before anything checks the text,
//! and comes from the library's directory and nowhere else, so a library
//! document cannot reach the data plane (`/api/...`) or another origin.

use std::collections::BTreeSet;
use std::sync::Arc;

#[cfg(test)]
use dialog_capability::Did;
use dialog_reactor::installs::COMPONENTS;
use dialog_reactor::trial::Asked;
use tonk_document::Says;
use tonk_library::{Load, include};
use url::Url;

use crate::TonkWorkerError;

/// What a space is seeded with, by the name its install is recorded under.
pub(super) use dialog_reactor::installs::SPACE;

/// What a profile is seeded with, by the name its install is recorded under.
pub(super) use dialog_reactor::installs::PROFILE;

/// The library at `source`, a name under `/library/`, whole: each of its
/// files with what it includes put in. A file that is missing is a fault of
/// the deployment, not of a client.
///
/// The served library has each source whole in one file, written so by
/// `rust/tonk-ui/scripts/whole-library.sh`: read as the sources stand, a
/// profile's is some three hundred requests before a new person's first page.
pub(super) async fn document(source: &str) -> Result<String, TonkWorkerError> {
    let name = source.strip_prefix("/library/").unwrap_or(source);
    let files = match source {
        _ if SERVED => &[name],
        SPACE => tonk_library::SPACE,
        PROFILE => tonk_library::PROFILE,
        _ => &[name],
    };
    let failed = |file: &str, reason: String| {
        TonkWorkerError::Internal(format!("the library's {file} cannot be read: {reason}"))
    };
    let mut texts = Vec::new();
    for file in files {
        let url = tonk_library::root().join(file);
        let url = url.map_err(|error| failed(file, error.to_string()))?;
        let read = Library.load(&url).await;
        let bytes = read.map_err(|reason| failed(file, reason))?;
        texts.push(String::from_utf8(bytes).map_err(|error| failed(file, error.to_string()))?);
    }
    text(&texts.join("\n")).await
}

/// The library at `source` as this worker ships it. Where the build read it,
/// nothing is fetched: a new person would wait for the text, and an install
/// needs what it says and the version of it alone.
pub(super) async fn edition(source: &str) -> Result<Edition, TonkWorkerError> {
    match MADE.then(|| tonk_library_facts::of(source)).flatten() {
        Some(made) => Ok(Edition {
            version: made.version.to_owned(),
            text: None,
        }),
        None => Ok(document(source).await?.into()),
    }
}

/// A library as it is installed.
#[derive(Clone)]
pub(super) struct Edition {
    /// The [`version`] of its text.
    pub(super) version: String,
    /// Its text, unless the build read it.
    text: Option<Arc<str>>,
}

impl Edition {
    /// What it says, where the build read it.
    pub(super) fn made(&self) -> Option<Says> {
        MADE.then(|| tonk_library_facts::says(&self.version))?
    }

    /// Its text. One the build read is fetched from `source` for it.
    pub(super) async fn text(&self, source: &str) -> Result<Arc<str>, TonkWorkerError> {
        match &self.text {
            Some(text) => Ok(text.clone()),
            None => Ok(document(source).await?.into()),
        }
    }
}

impl From<&str> for Edition {
    fn from(text: &str) -> Self {
        Self {
            version: version(text),
            text: Some(text.into()),
        }
    }
}

impl From<&String> for Edition {
    fn from(text: &String) -> Self {
        text.as_str().into()
    }
}

impl From<String> for Edition {
    fn from(text: String) -> Self {
        text.as_str().into()
    }
}

/// Whether what the build read off the library is used. Not where `trunk
/// serve` puts an edited library in while the app runs: the worker would be
/// another with each edit, and the page start anew. Nor in the hosted writer,
/// whose size is limited: with neither, the build's facts are left out of the
/// binary.
const MADE: bool = !cfg!(feature = "hosted-writer") && !(SERVED && cfg!(debug_assertions));

/// `text`, which stands in the library's directory, with what it includes
/// put in.
pub(super) async fn text(text: &str) -> Result<String, TonkWorkerError> {
    match include(text, &tonk_library::root(), &Library).await {
        Ok(included) => Ok(included.text),
        Err(missing) => Err(TonkWorkerError::Internal(format!(
            "a library document is not whole: {}",
            unmet(&missing)
        ))),
    }
}

/// Each of `missing`, at its line.
pub(super) fn unmet(missing: &[tonk_library::Missing]) -> String {
    let said = missing
        .iter()
        .map(|missing| format!("line {}: {}", missing.span.start.line + 1, missing.message));
    said.collect::<Vec<_>>().join("; ")
}

/// Whether the library is read from the deployment that serves this worker,
/// and not from the copy in the binary.
const SERVED: bool = cfg!(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(test),
    not(feature = "hosted-writer")
));

/// Reads the library's own files. Wherever they are read from, they are
/// located at [`tonk_library::ROOT`].
struct Library;

impl Load for Library {
    async fn load(&self, uri: &Url) -> Result<Vec<u8>, String> {
        if !within(&tonk_library::root(), uri) {
            return Err("a library document can only include the library's files".to_owned());
        }
        read(uri).await
    }
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(test),
    not(feature = "hosted-writer")
))]
async fn read(uri: &Url) -> Result<Vec<u8>, String> {
    super::repository::fetch_library_bytes(&format!("/library{}", uri.path()))
        .await
        .map_err(|error| error.to_string())
}

#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(test),
    not(feature = "hosted-writer")
)))]
async fn read(uri: &Url) -> Result<Vec<u8>, String> {
    tonk_library::Bundled.load(uri).await
}

/// Whether what was served as the library's file at `url`, of the type `kind`,
/// is the app's page: a deployment answers so for a file it does not have,
/// with a success.
#[cfg(any(
    test,
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(feature = "hosted-writer")
    )
))]
pub(super) fn is_missing(url: &str, kind: Option<&str>) -> bool {
    let page = kind.is_some_and(|kind| {
        let kind = kind.split(';').next().unwrap_or_default();
        kind.trim().eq_ignore_ascii_case("text/html")
    });
    page && !url.ends_with(".html")
}

/// Whether `uri` is inside the directory `root`: same origin, a path
/// under the root's, and no query. `Url` has already normalized `..`
/// segments away, so a prefix test cannot be walked out of.
pub(super) fn within(root: &Url, uri: &Url) -> bool {
    uri.scheme() == root.scheme()
        && uri.host_str() == root.host_str()
        && uri.port_or_known_default() == root.port_or_known_default()
        && uri.path().starts_with(root.path())
        && uri.query().is_none()
}

/// The library as a move from an earlier release reads it, whole.
pub(crate) struct Shipped;

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl dialog_reactor::Libraries for Shipped {
    async fn text(&self, source: &str) -> Result<String, String> {
        document(source).await.map_err(|error| error.to_string())
    }

    fn converts(&self, asked: &Asked) -> bool {
        let all = std::env::var_os(dialog_reactor::trial::CONVERT);
        dialog_reactor::trial::converts(all.as_deref())
            || dialog_reactor::trial::moves_unasked(asked)
            || CONVERTING.lock().iter().any(|held| held.covers(asked))
    }

    fn asks_before_sending(&self) -> bool {
        true
    }
}

/// The spaces a person asked to have converted, on the space's page. Until
/// this worker ends: a space that was converted needs no asking.
static CONVERTING: parking_lot::Mutex<BTreeSet<Asked>> = parking_lot::Mutex::new(BTreeSet::new());

/// Have the space of `branch` converted when it is opened next: of a profile's
/// branch, the account it follows, and none that the profile holds beside it.
pub(crate) fn convert(branch: &dialog_repository::Branch) {
    let asked = Asked::of(branch);
    READING.lock().remove(&asked);
    CONVERTING.lock().insert(asked);
}

/// The spaces a person chose to go on reading as they are, until this worker
/// ends. They are asked again then.
static READING: parking_lot::Mutex<BTreeSet<Asked>> = parking_lot::Mutex::new(BTreeSet::new());

/// Have the space of `branch` shown as it is, to be read, and not moved.
pub(crate) fn only_read(branch: &dialog_repository::Branch) {
    READING.lock().insert(Asked::of(branch));
}

/// Whether the person chose that ([`only_read`]).
pub(crate) fn is_only_read(branch: &dialog_repository::Branch) -> bool {
    READING.lock().contains(&Asked::of(branch))
}

/// Whether the person asked to have the space of `branch` moved ([`convert`]).
pub(crate) fn is_converted(branch: &dialog_repository::Branch) -> bool {
    let asked = Asked::of(branch);
    CONVERTING.lock().iter().any(|held| held.covers(&asked))
}

/// The same for `space`, which follows no account.
#[cfg(test)]
pub(crate) fn convert_space(space: &Did) {
    CONVERTING.lock().insert(Asked::space(space));
}

/// The version `text`, a library whole, is recorded under when installed:
/// `seed:` and its blake3. What it includes is in it, so a change to an
/// included file moves the version as one to the document does.
///
/// The hash is the identity, so two devices installing the same seed derive
/// the same entity and converge. The source it came from rides
/// `xyz.tonk.seed/source` alongside, since a custom seed is a different URL
/// at the same shape.
pub(super) fn version(text: &str) -> String {
    dialog_reactor::installs::seed(text)
}

/// The directory of the `<code-editor>` languages a space can install
/// one at a time, each `language/<id>.clj`. Generated by
/// `rust/tonk-code/scripts/build.mjs`, so they are admitted by shape, not
/// listed here: the library is the set that exists, and a name that is
/// not in it fails to load like any missing file.
pub(super) const LANGUAGES: &str = "language/";

/// Whether `name` is a component a space can install from the palette
/// (`library/install`): one of [`COMPONENTS`], or a language,
/// `language/<id>` with an id of lower-case letters, digits and dashes
/// (which keeps it one file inside [`LANGUAGES`]).
fn is_component(name: &str) -> bool {
    COMPONENTS.iter().any(|(component, _)| *component == name)
        || name.strip_prefix(LANGUAGES).is_some_and(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Whether `source` is a component's library file (`/library/<name>.clj`).
pub(super) fn is_component_url(source: &str) -> bool {
    source
        .strip_prefix("/library/")
        .and_then(|file| file.strip_suffix(".clj"))
        .is_some_and(is_component)
}

/// The library file a component entity (`tonk:library/<name>`) names, when
/// it is one of [`COMPONENTS`] or a language.
pub(super) fn component_url(component: &str) -> Option<String> {
    let name = component.strip_prefix("tonk:library/")?;
    is_component(name).then(|| format!("/library/{name}.clj"))
}

/// Install a library component into the space it was asked in, or bring
/// the installed one up to the shipped version. Like the space's seed, a
/// component is recorded and upgraded on mount; unlike it, a space can have
/// several (see `repository::install_component`).
#[dialog_capability::provider]
impl dialog_capability::Provider<tonk_schema::command::InstallComponent>
    for crate::router::CommandEnv
{
    async fn execute(
        &self,
        command: tonk_schema::command::InstallComponent,
    ) -> tonk_schema::invocation::Outcome {
        use tonk_schema::invocation::{Done, Failure};
        let entity = command.component;
        let component = entity.to_string();
        let Some(source) = component_url(&component) else {
            tonk_common::log!("library/install: '{component}' is not a library component");
            return Err(Failure::new(format!(
                "{component} is not a library component"
            )));
        };
        let (repo, branch) = (self.origin().repo.clone(), self.origin().branch.clone());
        let tonk = self.state().read().await;
        match super::repository::install_component(&tonk, &repo, &branch, &source).await {
            Ok(true) => {
                tonk_common::log!("library/install: {source} installed in {repo}");
                Done::with(entity)
            }
            // Already current: the space has what was asked for.
            Ok(false) => {
                tonk_common::log!("library/install: {source} is current in {repo}");
                Done::with(entity)
            }
            Err(error) => {
                tonk_common::log!("library/install: {source} into {repo} failed: {error}");
                Err(Failure::new(format!(
                    "installing {component} failed: {error}"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_service_worker);

    /// Every library a branch is seeded with, and every component a space
    /// can install, is there for a host that has no served library.
    #[dialog_common::test]
    async fn it_reads_every_library_whole() {
        let names = COMPONENTS.map(|(name, _)| format!("/library/{name}.clj"));
        let named = names.iter().map(String::as_str);
        for source in [SPACE, PROFILE, "/library/language/python.clj"]
            .into_iter()
            .chain(named)
        {
            let text = document(source).await.unwrap();
            assert!(!text.contains("\"@include "), "{source}");
        }
        assert!(document("/library/missing.clj").await.is_err());
        assert!(
            text(r#"(assert (a:b :c/d "@include /api/x"))"#)
                .await
                .is_err()
        );
        assert!(
            text(r#"(assert (a:b :c/d "@include https://tonk.test/x"))"#)
                .await
                .is_err()
        );
    }

    /// What the build read is of the very text an install would be read from
    /// otherwise, under the version it would be recorded at. A text that is
    /// any other is read.
    #[dialog_common::test]
    async fn it_installs_what_the_build_read_of_the_same_text() {
        let mut sources = Vec::new();
        for made in tonk_library_facts::made() {
            let shipped = edition(made.source).await.unwrap();
            let text = document(made.source).await.unwrap();
            assert_eq!(shipped.version, version(&text), "{}", made.source);
            assert!(shipped.text.is_none() && shipped.made().is_some());
            assert_eq!(*shipped.text(made.source).await.unwrap(), *text);
            assert!(Edition::from(text + "\n").made().is_none());
            sources.push(made.source);
        }
        assert!(sources.contains(&SPACE) && sources.contains(&PROFILE));
        let editor = edition("/library/code-editor.clj").await.unwrap();
        assert!(editor.text.is_some() && editor.made().is_none());
    }

    /// A file the deployment does not have comes as the app's page.
    #[dialog_common::test]
    fn it_takes_no_page_for_a_library_file() {
        let page = Some("text/html; charset=utf-8");
        assert!(is_missing("/library/issue.clj", page));
        assert!(is_missing("/library/tasks/render.js", Some("Text/HTML")));
        assert!(!is_missing("/library/version-control/console.html", page));
        for kind in [None, Some("application/octet-stream"), Some("text/plain")] {
            assert!(!is_missing("/library/issue.clj", kind), "{kind:?}");
        }
    }

    #[dialog_common::test]
    fn it_names_languages_as_components_by_their_path() {
        assert_eq!(
            component_url("tonk:library/language/python").as_deref(),
            Some("/library/language/python.clj")
        );
        assert_eq!(
            component_url("tonk:library/code-editor").as_deref(),
            Some("/library/code-editor.clj")
        );
        assert!(is_component_url("/library/language/common-lisp.clj"));
        for name in [
            "language/",
            "language/../core",
            "language/a/b",
            "language/Python",
            "language/py.thon",
            "languages/python",
            "core",
        ] {
            assert_eq!(
                component_url(&format!("tonk:library/{name}")),
                None,
                "{name}"
            );
        }
    }

    /// Installing something that is not one of the library's components
    /// is refused with an outcome naming it, before anything is fetched or
    /// written.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[dialog_common::test]
    async fn it_refuses_to_install_what_is_not_a_library_component() {
        let state = crate::router::command::tests::native::test_state().await;
        let env = crate::router::CommandEnv::new(state, crate::router::CommandOrigin::default());
        let command = tonk_schema::command::InstallComponent {
            this: "id:install".parse().unwrap(),
            component: "tonk:library/core".parse().unwrap(),
            time: 0.0,
        };
        let outcome =
            dialog_capability::Provider::<tonk_schema::command::InstallComponent>::execute(
                &env, command,
            )
            .await;
        assert!(
            matches!(&outcome, Err(failure) if failure.0.contains("not a library component")),
            "{outcome:?}"
        );
    }
}
