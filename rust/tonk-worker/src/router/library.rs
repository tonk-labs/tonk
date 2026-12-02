//! Where the standard library lives, so its documents can `!include`.
//!
//! The service worker already fetches the library from its own origin
//! (`/library/core.yaml`), so a library document has a real location:
//! the served `/library/` directory. Documents are parsed there and an
//! `!include` resolves against it the way a relative URL in a served
//! page would, so `./table/connected.js` beside `table.yaml` is fetched
//! from `/library/table/connected.js`, the same served asset set.
//!
//! The location is the directory rather than one file because seeds are
//! composed: a scaffold, a generated snippet naming the repository, an
//! agent supplement, concatenated into one body. Every library document
//! sits in that one directory, so relative references resolve alike
//! whichever file they were written in.
//!
//! Natively and in the hosted writer there is no browser origin, and the library documents are compiled
//! in, so they live at [`tonk_library::ROOT`] and what they include is
//! served from the copies `tonk-library` bundles. Reading the source
//! tree instead would work on a developer's machine and nowhere else:
//! CI runs native suites from a test archive that does not carry it.
//!
//! Only the library is loaded this way. The loader refuses anything
//! outside the library directory, so a library document cannot reach
//! the data plane (`/api/...`) or another origin by including it.

use tonk_notation::{Load, Syntax, Url, expand, parse_at};

use crate::TonkWorkerError;

/// Where library documents live, or `None` where the library has no
/// location: a service worker that cannot name its origin. A document
/// parsed without a location still seeds; it just cannot include. A wasm
/// unit test is not a service worker, so it reads the compiled-in library,
/// as a native worker does.
pub(super) fn location() -> Option<Url> {
    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(test),
        not(feature = "hosted-writer")
    ))]
    {
        // The directory the service worker serves the library from.
        let origin = super::repository::worker_origin()?;
        Url::parse(&format!("{origin}/library/")).ok()
    }
    #[cfg(not(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(test),
        not(feature = "hosted-writer")
    )))]
    {
        Url::parse(tonk_library::ROOT).ok()
    }
}

/// Loads what a library document includes, from the library directory
/// and nowhere else.
pub(super) struct Library {
    root: Url,
}

impl Library {
    fn new(root: Url) -> Self {
        Self { root }
    }

    /// The served asset path used in existing browser seed versions, even
    /// when this copy was loaded from the bundled library.
    fn version_path(&self, uri: &Url) -> Option<String> {
        let relative = uri.path().strip_prefix(self.root.path())?;
        Some(format!("/library/{relative}"))
    }

    fn contains(&self, uri: &Url) -> bool {
        within(&self.root, uri)
    }
}

impl Load for Library {
    async fn load(&self, uri: &Url) -> Result<Vec<u8>, String> {
        if !self.contains(uri) {
            return Err(format!(
                "a library document can only include files from `{}`",
                self.root
            ));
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
    super::repository::fetch_library_bytes(uri.path())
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

/// Parse a library body at the library's location and inline what it
/// includes. A parse or include failure is a deployment fault, not a
/// client one, and surfaces as an internal error naming the first
/// diagnostic.
pub(super) async fn parse(text: &str) -> Result<Syntax, TonkWorkerError> {
    let Some(root) = location() else {
        return parsed(tonk_notation::parse(text));
    };
    let mut syntax = parsed(parse_at(root.clone(), text))?;
    let unexpanded = expand(&mut syntax, &Library::new(root)).await;
    if let Some(first) = unexpanded.first() {
        return Err(TonkWorkerError::Internal(format!(
            "library include failed at {}:{}: {}",
            first.range.start.line + 1,
            first.range.start.character + 1,
            first.message
        )));
    }
    Ok(syntax)
}

/// The version a library document is recorded under when installed:
/// `seed:` and blake3 of its text and, when it includes files, of each
/// file it includes, path and bytes, so a change to an included file
/// moves the version as a change to the document does and a space
/// upgrades to it. A document that includes nothing, or one with no
/// location to include from, keeps the version of its text alone, which
/// is what every release recorded before included files counted.
///
/// The hash is the identity, so two devices installing the same seed derive
/// the same entity and converge. It is taken over what was fetched rather
/// than read from a build manifest, so it cannot disagree with the bytes
/// that were installed. The source it came from rides
/// `xyz.tonk.seed/source` alongside, since a custom seed is a different URL
/// at the same shape.
pub(super) async fn version(text: &str) -> String {
    yaml_version(text).await
}

/// The version of the library document fetched from `source`: [`version`]
/// for a YAML document, and for one in the dialog notation (`.clj`) the hash
/// of its text. The notation has no form that loads another file, so the
/// text is all a notation document installs.
///
/// GAP: a notation library's views are not installed (see
/// `repository::lower_notation`), so the files they live in, such as
/// `notebook-views.clj`, are not part of the version. Once views ship with
/// a library, the files they are read from join this hash, as the files a
/// YAML document includes join its version.
pub(super) async fn version_of(source: &str, text: &str) -> String {
    if is_notation(source) {
        return format!("seed:{}", blake3::hash(text.as_bytes()).to_hex());
    }
    yaml_version(text).await
}

async fn yaml_version(text: &str) -> String {
    let alone = || format!("seed:{}", blake3::hash(text.as_bytes()).to_hex());
    let Some(root) = location() else {
        return alone();
    };
    let parsed = parse_at(root.clone(), text);
    let Some(mut syntax) = parsed.syntax else {
        return alone();
    };
    let recording = Recording {
        library: Library::new(root),
        read: std::sync::Mutex::new(Vec::new()),
    };
    // A file that fails to load is left out here and refused by the
    // install, which reads the same files.
    let _ = expand(&mut syntax, &recording).await;
    let mut read = recording
        .read
        .into_inner()
        .unwrap_or_else(|poison| poison.into_inner());
    if read.is_empty() {
        return alone();
    }
    read.sort();
    let mut hasher = blake3::Hasher::new();
    hasher.update(text.as_bytes());
    for (path, bytes) in &read {
        hasher.update(&(path.len() as u64).to_be_bytes());
        hasher.update(path.as_bytes());
        hasher.update(&(bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    }
    format!("seed:{}", hasher.finalize().to_hex())
}

/// A [`Library`] loader that keeps what it read, path and bytes.
struct Recording {
    library: Library,
    read: std::sync::Mutex<Vec<(String, Vec<u8>)>>,
}

impl Load for Recording {
    async fn load(&self, uri: &Url) -> Result<Vec<u8>, String> {
        let bytes = self.library.load(uri).await?;
        let path = self
            .library
            .version_path(uri)
            .ok_or_else(|| format!("included file {uri} has no library-relative path"))?;
        self.read
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push((path, bytes.clone()));
        Ok(bytes)
    }
}

fn parsed(parsed: tonk_notation::Parsed) -> Result<Syntax, TonkWorkerError> {
    if let Some(first) = parsed.diagnostics.first() {
        return Err(TonkWorkerError::Internal(format!(
            "library does not parse at {}:{}: {}",
            first.range.start.line + 1,
            first.range.start.character + 1,
            first.message
        )));
    }
    parsed
        .syntax
        .ok_or_else(|| TonkWorkerError::Internal("library is empty".to_owned()))
}

/// The library's components a space can install from the palette
/// (`library/install`): every top-level library document but the two each
/// branch is seeded with, `core.yaml` (every space) and `profile.yaml` (the
/// profile branch). Only these, and the [`LANGUAGES`]: a component names a
/// library file by its name, so the list is what keeps an install to the
/// library.
pub(super) const COMPONENTS: [&str; 9] = [
    "code-editor",
    "issue",
    "meta",
    "notebook",
    "prose-editor",
    "table",
    "tasks",
    "tree-inspector",
    "version-control",
];

/// The directory of the `<code-editor>` languages a space can install
/// one at a time, each `language/<id>.yaml`. Generated by
/// `rust/tonk-code/scripts/build.mjs`, so they are admitted by shape, not
/// listed here: the library is the set that exists, and a name that is
/// not in it fails to load like any missing file.
pub(super) const LANGUAGES: &str = "language/";

/// Whether `name` is a component: one of [`COMPONENTS`], or a language,
/// `language/<id>` with an id of lower-case letters, digits and dashes
/// (which keeps it one file inside [`LANGUAGES`]).
fn is_component(name: &str) -> bool {
    COMPONENTS.contains(&name)
        || name.strip_prefix(LANGUAGES).is_some_and(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Each library document that has a successor, and that successor: a
/// space recorded as running the first is moved to the second on its next
/// mount, and a new install takes the second. A YAML document and its port
/// to the notation (`.clj`) are the pairs this is for.
///
/// Empty until a port is ready. A pair is listed once a space moved by it
/// behaves as it did: the seed-upgrade tests that move a space
/// (`a_space_on_the_yaml_notebook_moves_to_its_notation_port`, and
/// `a_main_seed_moves_to_its_notation_port` for a main seed) pass for it,
/// run with the pair. After the move the lineage has one live install; no
/// claim of the old install is left unless the port declares it; every
/// claim the space wrote is unchanged; a command has the one effect it had;
/// the queries the library's pages make answer the same rows; and the next
/// mount upgrades nothing.
///
/// A port may give a definition another identity: the move is what
/// migrates the space to it. The identity report
/// (`the_identity_report_is_the_reviewed_one`) lists those changes for
/// review; it does not gate a pair.
pub(crate) const SUCCESSORS: &[(&str, &str)] = &[];

/// The successor table a worker resolves library sources through: the
/// shipped [`SUCCESSORS`], or another table a test moves spaces with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Successors(pub(crate) &'static [(&'static str, &'static str)]);

impl Successors {
    /// The table this worker ships.
    pub(crate) const SHIPPED: Successors = Successors(SUCCESSORS);

    /// The document a space recorded as running `source` runs now: the
    /// last successor in the chain from `source`, or `source` itself. A
    /// chain is followed at most as many steps as the table has pairs, so
    /// a cycle in it ends rather than loops.
    pub(crate) fn shipped<'a>(&self, source: &'a str) -> &'a str {
        let mut current = source;
        for _ in 0..self.0.len() {
            match self.0.iter().find(|(from, _)| *from == current) {
                Some((_, to)) => current = to,
                None => break,
            }
        }
        current
    }
}

/// A library document's source without its notation's extension, so that
/// `/library/notebook.yaml` and `/library/notebook.clj` read as the one
/// document they are: two spellings of one library, installed, upgraded and
/// reverted as one lineage. Any other source is its own.
pub(super) fn document(source: &str) -> &str {
    source
        .strip_suffix(".yaml")
        .or_else(|| source.strip_suffix(".clj"))
        .unwrap_or(source)
}

/// Whether `source` is written in the dialog notation rather than YAML.
pub(super) fn is_notation(source: &str) -> bool {
    source.ends_with(".clj")
}

/// Whether `source` is a component's library file (`/library/<name>.yaml`,
/// or `/library/<name>.clj` for one written in the dialog notation).
pub(super) fn is_component_url(source: &str) -> bool {
    source
        .strip_prefix("/library/")
        .and_then(|file| {
            file.strip_suffix(".yaml")
                .or_else(|| file.strip_suffix(".clj"))
        })
        .is_some_and(is_component)
}

/// The library file a component entity (`tonk:library/<name>`) names, when
/// it is one of [`COMPONENTS`] or a language: its YAML document, or the
/// successor [`SUCCESSORS`] lists for it.
pub(super) fn component_url(component: &str) -> Option<String> {
    let name = component.strip_prefix("tonk:library/")?;
    is_component(name).then(|| {
        Successors::SHIPPED
            .shipped(&format!("/library/{name}.yaml"))
            .to_owned()
    })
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
        let entity = command.component.0;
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

/// `library` with each `key: !include/text ./path` field replaced by a
/// block scalar of the bundled file it names, for tests that send a library
/// document as plain notation, which has no location to include from.
#[cfg(test)]
pub(crate) fn inline_includes(library: &str) -> String {
    let mut out = String::new();
    for line in library.lines() {
        let Some((key, path)) = line.split_once(": !include/text ") else {
            out.push_str(line);
            out.push('\n');
            continue;
        };
        let indent = key.len() - key.trim_start().len() + 2;
        let uri = tonk_library::location(path.trim().trim_start_matches("./"));
        let text = tonk_library::Bundled
            .get(&uri)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .unwrap_or_else(|| panic!("{path} is bundled"));
        out.push_str(key);
        out.push_str(": |\n");
        for content in text.lines() {
            if !content.is_empty() {
                out.push_str(&" ".repeat(indent));
                out.push_str(content);
            }
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_service_worker);

    fn library() -> Library {
        Library::new(Url::parse("https://tonk.test/library/").unwrap())
    }

    /// A document that includes nothing keeps the version of its text, the
    /// one every space recorded before included files counted, so it is
    /// not reinstalled. One that includes files is versioned over them
    /// too, so an edit to an included file alone reaches the spaces that
    /// installed it.
    #[dialog_common::test]
    async fn it_versions_a_document_over_what_it_includes() {
        let alone = |text: &str| format!("seed:{}", blake3::hash(text.as_bytes()).to_hex());
        let plain = "concept!: &a\n  description: A.\n";
        assert_eq!(version(plain).await, alone(plain));

        let component = include_str!("../../../tonk-core/assets/library/tree-inspector.yaml");
        assert_ne!(
            version(component).await,
            alone(component),
            "the included methods are part of its version"
        );
        assert_eq!(version(component).await, version(component).await);
    }

    #[dialog_common::test]
    fn it_names_languages_as_components_by_their_path() {
        assert_eq!(
            component_url("tonk:library/language/python").as_deref(),
            Some("/library/language/python.yaml")
        );
        assert_eq!(
            component_url("tonk:library/code-editor").as_deref(),
            Some("/library/code-editor.yaml")
        );
        assert!(is_component_url("/library/language/common-lisp.yaml"));
        assert!(is_component_url("/library/notebook.clj"));
        assert!(!is_component_url("/library/core.clj"));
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

    #[dialog_common::test]
    fn included_files_keep_the_served_version_path_on_every_host() {
        for root in ["https://tonk.test/library/", "tonk-library:///"] {
            let root = Url::parse(root).unwrap();
            let included = root.join("./table/connected.js").unwrap();
            assert_eq!(
                Library::new(root).version_path(&included).as_deref(),
                Some("/library/table/connected.js")
            );
        }
    }

    #[dialog_common::test]
    fn it_admits_files_inside_the_library() {
        let root = library();
        let base = Url::parse("https://tonk.test/library/table.yaml").unwrap();
        assert!(root.contains(&base.join("./table/connected.js").unwrap()));
        assert!(root.contains(&base.join("/library/core.yaml").unwrap()));
    }

    #[dialog_common::test]
    fn it_refuses_anything_outside_the_library() {
        let root = library();
        let base = Url::parse("https://tonk.test/library/table.yaml").unwrap();
        for reference in [
            "../api/repository/x",
            "/api/repository/x",
            "https://elsewhere.test/library/core.yaml",
            "./core.yaml?x=1",
        ] {
            assert!(
                !root.contains(&base.join(reference).unwrap()),
                "{reference} must not load"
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
            component: tonk_schema::domain::command::current::install_component::Component(
                "tonk:library/core".parse().unwrap(),
            ),
            time: tonk_schema::domain::command::current::install_component::Time(0.0),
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

    /// Natively the library is the bundled copy: a library body parses
    /// at the bundled root, and an include it has no business making is
    /// refused rather than read from wherever the process happens to be.
    #[cfg(not(target_arch = "wasm32"))]
    #[dialog_common::test]
    async fn it_parses_a_library_body_at_the_bundled_root() {
        let syntax = parse("xyz.test!:\n  this: id:x\n  body: \"text\"\n")
            .await
            .unwrap();
        assert_eq!(syntax.base.as_str(), tonk_library::ROOT);

        let error = parse("xyz.test!:\n  this: id:x\n  body: !include ../../etc/passwd\n")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("include"), "{error}");
    }
}
